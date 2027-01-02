//! What a write sets off, inside its transaction (docs/decisions.md 2.2): stored computes recomputed
//! to a fixed point, then logic constraints checked. The writer notes each change ([`Effects::note`]),
//! before it for rows it is about to move or delete and after it for rows it wrote; [`Effects::settle`]
//! runs everything due and returns the broken constraints. Every read and write here is a trusted
//! framework one: computes receive `{}` as params, so a stored value never depends on who wrote it;
//! constraints receive the caller's full params. A recompute writes only the computed columns and
//! leaves `version`, `updated_at` and `updated_by` alone.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use serde_json::{Value as Json, json};
use zn_engine::compile::ROOT_ALIAS;
use zn_engine::encoding::system_encoding;
use zn_engine::manifest::{Constraint, FieldKind, OnDelete};
use zn_engine::physical::{LINK_SOURCE, LINK_TARGET};
use zn_engine::registry::{Model, ModelRef, Registry, Storage};
use zn_runtime::{Call, Expect, LogicCode, LogicError, Output};
use zn_sql::query::{
    CascadeTerm, Col, Cond, Failing, FailingCheck, Fit, NotRelied, Reach, ReachEdge, Reliance,
    RowLock, Select, TableRef, Update, Value,
};
use zn_sql::render::ReachCursor;
use zn_sql::{Ident, Tx};

use crate::error::LogicFault;
use crate::load::{Loader, Locked, Tree, Trusted};
use crate::mixed;
use crate::plan::{Group, Hop, Plan, Target, Watch, last_inverse, names_rows};
use crate::runtime::Runtime;
use crate::values;

/// The runs in a row of the groups of one rank after which a write gives up: only computes in a loop
/// run again, and those that keep changing each other never settle. Loops of one rank share the count.
const MAX_ROUNDS: usize = 256;

/// `ZN_CASCADE_INLINE`'s default: the rows a delete's walk reads and notes per page.
pub const REACH_PAGE: u32 = 10_000;

/// The walks one delete makes before it gives up (`ZN-S333`): each walk after the first means
/// another transaction attached a row below the delete, or moved one away, while its lock ran
/// (docs/decisions.md 2.2 "Rows attached during a walk"). The next walk runs at once: every row
/// the last one locked stays locked, so only a change inside the next lock statement's own
/// milliseconds can unsettle it, and a pause would hold those locks longer for nothing.
pub const WALK_TRIES: u32 = 3;

/// `ZN_RECOMPUTE_PAGE`'s default: the due ids one settle page recomputes or checks
/// (docs/decisions.md 2.2 "Settle pages").
pub const RECOMPUTE_PAGE: u32 = 1_000;

/// What happened to some rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Inserted, with their own stored computes already run (only what watches them through a
    /// relation, and their logic constraints, become due).
    Created,
    /// About to be deleted (noted before the delete: walking back needs the rows).
    Deleted,
    /// These fields were or are about to be written.
    Fields(BTreeSet<String>),
}

/// The series dates an update fills with the tenant's today, each with the rows whose date was null
/// before (docs/decisions.md 7.17 part 2): fields it writes on those rows only.
pub type Filled<'m> = BTreeMap<&'m str, BTreeSet<i64>>;

/// A logic constraint a row breaks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Broken {
    pub model: ModelRef,
    /// Index into the model's `constraints`.
    pub constraint: usize,
    pub id: i64,
    pub field: Option<String>,
    pub message: String,
}

/// The pending logic of one write.
pub struct Effects<'a> {
    tx: &'a Tx,
    registry: &'a Registry,
    plan: &'a Plan,
    runtime: &'a Arc<Runtime>,
    /// The caller's params, for logic constraints.
    params: Json,
    dues: Dues<ModelRef>,
    /// Rows a delete's walk reads and notes per page ([`Effects::reach_page`]).
    reach_page: u32,
    /// Whether a recompute's write refuses a computed reference newly pointing at a record a delete
    /// job is deleting ([`Effects::frozen_refs`]).
    frozen_refs: bool,
    /// Due ids per settle page ([`Effects::recompute_page`]).
    page: u32,
    /// Which lane a settle page's halving counts under ([`Effects::halving`]).
    halving: Halving,
    /// Settle pages this write tried again at half their ids ([`Effects::halvings`]).
    halvings: u64,
    /// Whether this write meets the delete jobs of its tenant ([`Effects::meets_jobs`]).
    jobs: bool,
    /// Money re-fits a currency switch left for after the recomputes ([`Effects::refit_update`]).
    refits: Refits,
    /// The groups of the rank a settle runs that are still to run, with their due ids: popped one at
    /// a time, so [`Effects::may_recompute`] sees a group due later in the same run (#940).
    round: BTreeMap<(ModelRef, usize), BTreeSet<i64>>,
    /// The groups with a total this run put back because its rows mix currencies, and since which
    /// nothing was written ([`Effects::may_agree_later`]).
    waiting: BTreeSet<(ModelRef, usize)>,
    /// What an install does with a total whose rows mix currencies ([`Effects::keep_mixed`]);
    /// `None` anywhere else, where such a total refuses the write.
    mixed: Option<mixed::Install<'a>>,
}

pub(crate) fn ident(s: &str) -> Result<Ident, LogicFault> {
    Ident::new(s).map_err(|e| LogicFault::Value {
        model: String::new(),
        field: s.to_owned(),
        message: e.to_string(),
    })
}

fn col(column: &Ident) -> Result<Col, LogicFault> {
    Ok(Col {
        alias: ident(ROOT_ALIAS)?,
        column: column.clone(),
    })
}

fn ints(ids: &BTreeSet<i64>) -> Vec<Value> {
    ids.iter().map(|&i| Value::Int(i)).collect()
}

/// The first column of `rows` as ids.
fn first_ids(rows: &[Vec<Option<Value>>]) -> BTreeSet<i64> {
    rows.iter()
        .filter_map(|r| match r.first() {
            Some(Some(Value::Int(i))) => Some(*i),
            _ => None,
        })
        .collect()
}

fn model_of(registry: &Registry, m: ModelRef) -> Result<&Model, LogicFault> {
    registry.get(m).ok_or_else(|| LogicFault::Value {
        model: String::new(),
        field: String::new(),
        message: "a model handle from another registry".into(),
    })
}

/// `logic.contract` for a value the logic returned that does not fit its field.
fn contract(module: &str, function: &str, model: &Model, field: &str, message: &str) -> LogicFault {
    LogicFault::Logic {
        module: module.to_owned(),
        function: function.to_owned(),
        error: LogicError::new(
            LogicCode::Contract,
            format!("{}.{field}: {message}", model.id),
        ),
    }
}

/// The columns of one returned row, checked like an API write.
pub(crate) fn returned(
    group: &Group,
    model: &Model,
    result: &zn_runtime::Batch,
    row: usize,
) -> Result<Vec<(String, Option<Value>)>, LogicFault> {
    let mut out = Vec::with_capacity(group.fields.len());
    for name in &group.fields {
        let field = model.field(name).ok_or_else(|| {
            contract(&group.module, &group.function, model, name, "no such field")
        })?;
        let value = result
            .column(name)
            .ok_or_else(|| format!("column {name} is missing"))
            .and_then(|c| values::read(&field.kind, c, row))
            .map_err(|m| contract(&group.module, &group.function, model, name, &m))?;
        out.push((name.clone(), value));
    }
    Ok(out)
}

/// The output columns of `group`.
pub(crate) fn specs(
    group: &Group,
    model: &Model,
) -> Result<Vec<zn_runtime::ColumnSpec>, LogicFault> {
    group
        .fields
        .iter()
        .map(|name| {
            model
                .field(name)
                .and_then(|f| values::spec(name, &f.kind, f.required))
                .ok_or_else(|| LogicFault::Value {
                    model: model.id.clone(),
                    field: name.clone(),
                    message: "a logic value of a kind no logic can return".into(),
                })
        })
        .collect()
}

impl<'a> Effects<'a> {
    #[must_use]
    pub fn new(
        tx: &'a Tx,
        registry: &'a Registry,
        plan: &'a Plan,
        runtime: &'a Arc<Runtime>,
        params: Json,
    ) -> Self {
        Self {
            tx,
            registry,
            plan,
            runtime,
            params,
            dues: Dues::default(),
            reach_page: REACH_PAGE,
            frozen_refs: false,
            page: RECOMPUTE_PAGE,
            halving: Halving::Request,
            halvings: 0,
            jobs: false,
            refits: Refits::new(),
            round: BTreeMap::new(),
            waiting: BTreeSet::new(),
            mixed: None,
        }
    }

    /// Makes due what watches `change` on the rows `ids` of `model`.
    ///
    /// # Errors
    /// Database errors walking relations back.
    pub async fn note(
        &mut self,
        model: ModelRef,
        ids: &[i64],
        change: &Change,
    ) -> Result<(), LogicFault> {
        self.note_filling(model, ids, change, &Filled::new()).await
    }

    /// [`Effects::note`] for a change that also fills the series dates `filled`: what `change` sets
    /// off takes every row of `ids`, what only a filled date sets off the rows it is filled on, so a
    /// row that keeps its date is neither recomputed nor judged for it. Each watch is walked at most
    /// once, as without them.
    ///
    /// # Errors
    /// As [`Effects::note`].
    pub async fn note_filling(
        &mut self,
        model: ModelRef,
        ids: &[i64],
        change: &Change,
        filled: &Filled<'_>,
    ) -> Result<(), LogicFault> {
        if ids.is_empty() {
            return Ok(());
        }
        if let (Some(mixed), Change::Created) = (&mut self.mixed, change) {
            mixed.created.extend(ids.iter().map(|&id| (model, id)));
        }
        let plan = self.plan;
        for watch in plan.watches(model) {
            let rows: BTreeSet<i64> = if applies(watch, change) {
                ids.iter().copied().collect()
            } else {
                filled
                    .iter()
                    .filter(|(date, _)| watch.triggers.contains(**date))
                    .flat_map(|(_, rows)| rows.iter().copied())
                    .collect()
            };
            if rows.is_empty() {
                continue;
            }
            let owners = self.walk(&watch.hops, rows, true).await?;
            if owners.is_empty() {
                continue;
            }
            self.dues.add(watch.target, watch.owner, owners);
        }
        Ok(())
    }

    /// Notes the rows `ids` of `model` as about to be deleted, with every row the database will
    /// delete with them (`on_delete: cascade`, recursively) and every reference it will empty
    /// (`set_null`). Call it before the delete: walking back needs the rows.
    ///
    /// The caller holds the rows `ids` `FOR UPDATE`, locked by an earlier statement: a row another
    /// transaction was moving is then noted where it is now, not where it was (#997), and a link row
    /// added to one waits for this transaction.
    ///
    /// One statement reads every row reached, each once ([`zn_sql::query::Reach`]): a row two
    /// paths reach is noted once and a cycle in the data ends. It runs behind a cursor of the
    /// transaction, declared with its first page ([`Effects::reach_page`] rows) in one round trip;
    /// a walk longer than a page is read and noted page by page, so no more than a page of the
    /// walk's ids is held at a time and nothing is left out at any size (CLAUDE.md rules 17 and
    /// 18). The finished walk is parked on the transaction and closed in the round trip of the next
    /// walk's declare, so a write set of many deletes keeps at most one finished walk open and pays
    /// no round trip to close it.
    ///
    /// The declare's round trip first locks the roots, every row something can hang from and every
    /// deleted row a `ref_many` link can point at ([`zn_sql::render::lock_reach`]), up to the
    /// pool's lock cap, so a row or link row another transaction attaches below the delete is
    /// either in the walk or waits for this transaction (#741). A walk whose tally (count and mark)
    /// differs from its lock's met a concurrent change while the lock ran, and is walked again (a row
    /// noted twice is noted once; counted in [`zn_sql::LaneStat::walk_redos`]), at most [`WALK_TRIES`]
    /// times. A walk past the cap, the first or a redo grown past it by the rows attached
    /// meanwhile, is locked and checked by no one: read once, as before (the gap handed to deletes
    /// too big for one request).
    ///
    /// The lock also takes the rows naming an owner the delete did not reach them by ([`owner_tags`]):
    /// another transaction can move one to a new owner, which its note must find. They have their own
    /// count, so they never cost the rows above their lock. Past the cap each page of the walk locks
    /// its own before it is noted ([`Effects::hold_page`]). So it does the rows that lose a reference
    /// others read through them ([`emptied_tags`]).
    ///
    /// Answers the rows the settled walk reached past the roots (`ids`): rows the delete takes by
    /// cascade or empties by `set_null`, which the caller charges to its write allowance (#743);
    /// none when nothing hangs below the model. Every walk, settled or not, is counted in
    /// [`zn_obs::walk`] once.
    ///
    /// A row the walk reaches that `kept` keeps stops the delete ([`Kept`]): each page is judged by
    /// one statement before it is noted, and the rows judged are locked as the owners' rows above are, so
    /// they stay as they were judged. A walk that reaches no such model sends what it sent without `kept`.
    ///
    /// # Errors
    /// Database errors; [`LogicFault::Kept`] when the delete reaches a row `kept` keeps; `ZN-S333`
    /// ([`zn_sql::DbError::Unsettled`]) when no walk of [`WALK_TRIES`] read what its lock read.
    pub async fn deleting(
        &mut self,
        model: ModelRef,
        ids: &[i64],
        kept: &Kept<'_>,
    ) -> Result<u64, LogicFault> {
        if ids.is_empty() {
            return Ok(0);
        }
        let (edges, meanings) = reach_edges(self.plan, model)?;
        if edges.is_empty() {
            self.note(model, ids, &Change::Deleted).await?;
            return Ok(0);
        }
        let reach = Reach {
            tenant: self.tx.tenant(),
            roots: ids.to_vec(),
            locked: linked_tags(self.plan, &meanings)?,
            edges,
            root: model_of(self.registry, model)?.table.clone(),
        };
        let mut walked = Walked::default();
        let out = self
            .walk_reach(model, &reach, (&meanings, kept), &mut walked)
            .await;
        // The roots are in the walk once each (and a self-referencing model's descendants under
        // the roots' tag too), so the rows past them are the walk's rows less the roots.
        let past = walked
            .rows
            .saturating_sub(u64::try_from(ids.len()).unwrap_or(u64::MAX));
        zn_obs::walk(past, walked.pages);
        out.map(|()| past)
    }

    /// Sets the rows a delete's walk reads and notes per page (`ZN_CASCADE_INLINE`, at least 1).
    pub fn reach_page(&mut self, rows: u32) {
        self.reach_page = rows.max(1);
    }

    /// Notes one page of a delete's walk: each model's reached rows as deleted, each emptied
    /// reference as a change of its field.
    async fn noted(
        &mut self,
        root: ModelRef,
        meanings: &[Meaning],
        rows: &[(i64, i64)],
    ) -> Result<(), LogicFault> {
        let mut by_tag: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
        for (tag, id) in rows {
            by_tag.entry(*tag).or_default().push(*id);
        }
        for (tag, ids) in by_tag {
            let Some(meaning) = usize::try_from(tag).ok().and_then(|i| meanings.get(i)) else {
                return Err(LogicFault::Value {
                    model: model_of(self.registry, root)?.id.clone(),
                    field: String::new(),
                    message: format!("a delete's walk answered tag {tag}, which it never asked"),
                });
            };
            let (m, change) = meaning.change();
            self.note(m, &ids, &change).await?;
        }
        Ok(())
    }

    /// The owner rows reached from `ids` by walking a watch's `hops` backwards. The rows it steps back
    /// over are locked first ([`Effects::back_over`]), `ids` too unless this write holds them (`held`): it
    /// wrote, created or is deleting them.
    async fn walk(
        &self,
        hops: &[Hop],
        mut ids: BTreeSet<i64>,
        mut held: bool,
    ) -> Result<BTreeSet<i64>, LogicFault> {
        for hop in hops.iter().rev() {
            if ids.is_empty() {
                break;
            }
            ids = if held {
                let read = self.back(hop, &ids)?;
                self.found_back(hop, self.tx.select(&read).await)?
            } else {
                self.back_over(hop, &ids).await?
            };
            held = false;
        }
        Ok(ids)
    }

    /// The read of the rows of `hop.from` whose `hop.field` reaches one of `ids` of `hop.to`.
    fn back(&self, hop: &Hop, ids: &BTreeSet<i64>) -> Result<Select, LogicFault> {
        let from = model_of(self.registry, hop.from)?;
        let to = model_of(self.registry, hop.to)?;
        let field = from.field(&hop.field).ok_or_else(|| LogicFault::Value {
            model: from.id.clone(),
            field: hop.field.clone(),
            message: "no such field".into(),
        })?;
        let (table, select, filter) = match (&field.kind, &field.storage) {
            (FieldKind::Ref { .. }, Storage::Column(c)) => {
                (from.table.clone(), ident("id")?, c.clone())
            }
            (FieldKind::RefMany { .. }, Storage::Link(link)) => {
                (link.clone(), ident(LINK_SOURCE)?, ident(LINK_TARGET)?)
            }
            (FieldKind::Children { inverse, .. }, _) => {
                let column = to.field(inverse).and_then(|f| f.column()).ok_or_else(|| {
                    LogicFault::Value {
                        model: to.id.clone(),
                        field: inverse.clone(),
                        message: "the inverse reference has no column".into(),
                    }
                })?;
                (to.table.clone(), column.clone(), ident("id")?)
            }
            _ => {
                return Err(LogicFault::Value {
                    model: from.id.clone(),
                    field: hop.field.clone(),
                    message: "not a relation".into(),
                });
            }
        };
        Ok(Select {
            tenant: self.tx.tenant(),
            from: TableRef {
                table,
                alias: ident(ROOT_ALIAS)?,
            },
            columns: vec![col(&select)?],
            filter: Cond::In {
                col: col(&filter)?,
                values: ints(ids),
                negated: false,
            },
            order: vec![],
            limit: None,
            offset: None,
        })
    }

    /// The ids among `ids` of rows of `model` that exist. When the write meets delete jobs
    /// ([`Effects::meets_jobs`]), only the rows a hiding job leaves (a row going with one is not
    /// recomputed or checked: it goes with the job), locked in the mode `lock` in id order before
    /// anything is loaded, so the `ZN-H446` probe of a later statement ([`Effects::current`], the
    /// constraint load's root read) sees every job value committed before this write held the row.
    async fn existing(
        &self,
        model: &Model,
        ids: &[i64],
        lock: RowLock,
    ) -> Result<Vec<i64>, LogicFault> {
        let id = ident("id")?;
        let of_ids = Cond::In {
            col: col(&id)?,
            values: ids.iter().map(|&i| Value::Int(i)).collect(),
            negated: false,
        };
        let mut select = Select {
            tenant: self.tx.tenant(),
            from: TableRef {
                table: model.table.clone(),
                alias: ident(ROOT_ALIAS)?,
            },
            columns: vec![col(&id)?],
            filter: of_ids,
            order: vec![],
            limit: None,
            offset: None,
        };
        let rows = if self.jobs {
            let hidden = crate::hide::hidden(self.registry, model, &ident(ROOT_ALIAS)?, None)?;
            select.filter = Cond::And(vec![select.filter, hidden]);
            select.order = vec![zn_sql::query::OrderBy {
                col: col(&id)?,
                dir: zn_sql::query::Dir::Asc,
                nulls_first: false,
            }];
            self.tx.select_for_update(&select, lock).await
        } else {
            self.tx.select(&select).await
        }
        .map_err(LogicFault::db(format!("reading {}", model.id)))?;
        Ok(first_ids(&rows).into_iter().collect())
    }

    /// Runs every due recompute until nothing changes, then the money re-fits no recompute settled
    /// ([`Effects::refit_update`]), then every due logic constraint; returns the rows that break
    /// one. Each group's due ids go in pages of [`Effects::recompute_page`] ids, every page of a
    /// group before the next group; a page over a size limit is tried again at half its ids
    /// ([`Effects::halving`]), so no number of due rows is refused for its size alone
    /// (docs/decisions.md 2.2 "Settle pages").
    ///
    /// # Errors
    /// A logic failure (frames mapped), a returned value that does not fit its field
    /// (`logic.contract`), computes that keep changing each other, or a database error.
    pub async fn settle(&mut self) -> Result<Vec<Broken>, LogicFault> {
        self.settle_rounds(Only::Every, Refitting::Settled).await?;
        self.refit_left().await?;
        self.check_due().await
    }

    /// The recomputes of a settle over the groups of `only`: what is due of the lowest rank runs,
    /// what its writes make due is noted, and so on until nothing of `only` is due; every other
    /// group stays due. Whatever can still change what a group reads, or the currency its amount is
    /// fitted to, has a lower rank ([`Plan::rank`]), so a group runs after all of it and, outside a
    /// loop, once. The groups of a loop run together, again and again until none of them is due; a
    /// total there whose rows mix currencies waits for the others ([`Effects::may_agree_later`]).
    /// `refitting` says what a recompute writing a currency does with the amounts it leaves.
    ///
    /// The order is the plan's (rank, model, group, then ids ascending), the same for every write
    /// whatever it has due. Two writes can still meet the rows of one model in either order when it
    /// has groups of several ranks, or by what their ops locked before; that was so when the order
    /// followed what was due, and Postgres ends such a deadlock.
    async fn settle_rounds(
        &mut self,
        only: Only<'_>,
        refitting: Refitting,
    ) -> Result<(), LogicFault> {
        let plan = self.plan;
        let mut runs = Runs::default();
        while let Some((rank, due)) = self.dues.take_lowest(only, |(m, g)| plan.rank(m, g)) {
            self.round = due;
            self.waiting.clear();
            if !runs.allow(rank)
                && let Some(((first_model, first_group), _)) = self.round.first_key_value()
            {
                let model = model_of(self.registry, *first_model)?;
                let group = self.plan.computes(*first_model).get(*first_group);
                return Err(contract(
                    group.map_or("", |g| g.module.as_str()),
                    group.map_or("", |g| g.function.as_str()),
                    model,
                    group
                        .and_then(|g| g.fields.first())
                        .map_or("", String::as_str),
                    "stored computes keep changing each other",
                ));
            }
            // Each model's groups in dependency order; what they change of this rank is due in its
            // next run.
            while let Some(((m, g), ids)) = self.round.pop_first() {
                let model = model_of(self.registry, m)?;
                let Some(group) = self.plan.computes(m).get(g) else {
                    continue;
                };
                let ids: Vec<i64> = ids.into_iter().collect();
                let mut pages = Pager::new(&ids, self.page);
                let lock = written_lock(plan.writes_read_through(m, g));
                while let Some(page) = pages.next() {
                    let live = self.existing(model, page, lock).await?;
                    match self.recompute_kept(model, g, &live, only, refitting).await {
                        Ok((changed, refits)) => {
                            pages.done();
                            if !changed.is_empty() {
                                self.waiting.clear();
                            }
                            let columns: Vec<&Ident> = group
                                .fields
                                .iter()
                                .filter_map(|f| model.field(f).and_then(|f| f.column()))
                                .collect();
                            self.refits.written(m, &columns, &changed);
                            // A currency this page wrote: its deferred re-fits wait for the rest.
                            for (currency, rows, fits) in refits {
                                self.refits.add(m, &currency, &rows, &fits);
                            }
                            let fields = group.fields.iter().cloned().collect();
                            self.note(m, &changed, &Change::Fields(fields)).await?;
                        }
                        // Nothing of the page was written: the next run of the rank judges it.
                        Err(PageFault::Waits(_)) => {
                            pages.done();
                            self.waiting.insert((m, g));
                            self.dues
                                .add(Target::Compute(g), m, live.into_iter().collect());
                        }
                        Err(fault) => self.halve(&mut pages, live.len(), fault)?,
                    }
                }
            }
        }
        Ok(())
    }

    /// Checks every due logic constraint, in pages; returns the rows that break one.
    async fn check_due(&mut self) -> Result<Vec<Broken>, LogicFault> {
        let mut broken = Vec::new();
        for ((m, c), ids) in std::mem::take(&mut self.dues.constraints) {
            let model = model_of(self.registry, m)?;
            let ids: Vec<i64> = ids.into_iter().collect();
            let mut pages = Pager::new(&ids, self.page);
            while let Some(page) = pages.next() {
                let live = self.existing(model, page, RowLock::NoKeyUpdate).await?;
                match self.check(model, c, &live).await {
                    Ok(found) => {
                        pages.done();
                        broken.extend(found);
                    }
                    Err(fault) => {
                        self.halve(&mut pages, live.len(), PageFault::Unwritten(fault))?;
                    }
                }
            }
        }
        Ok(broken)
    }

    /// Recomputes `group` (the model's group `at`) for `ids` and writes the values that changed; returns
    /// those rows and, for a currency column the group writes, what the settle hands [`Refits`]
    /// ([`refit_rows`]). Before the write, what the rows leave by it is noted ([`Effects::note_leaving`]).
    /// A fault names whether it came before the page's `UPDATE` or after it ([`PageFault`]). On an
    /// install `mixes` takes the records whose rows mix currencies ([`mixed::found`]).
    async fn recompute(
        &mut self,
        model: &Model,
        (at, group): (usize, &Group),
        ids: &[i64],
        refitting: Refitting,
        mixes: &mut Vec<i64>,
    ) -> Result<(Vec<i64>, Vec<Refit>), PageFault> {
        let (columns, rows, current) = self
            .computed(model, group, ids, mixes)
            .await
            .map_err(PageFault::Unwritten)?;
        if rows.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        self.note_leaving(model, at, &columns, &rows, &current)
            .await
            .map_err(PageFault::Unwritten)?;
        self.write(model, group, columns, rows, &current, refitting)
            .await
            .map_err(PageFault::Written)
    }

    /// The values `group` computes for `ids` that differ from the stored ones: the group's
    /// columns, those rows with their new values, and the stored values. Writes nothing. `mixes` as
    /// in [`Effects::recompute`].
    async fn computed(
        &self,
        model: &Model,
        group: &Group,
        ids: &[i64],
        mixes: &mut Vec<i64>,
    ) -> Result<Computed, LogicFault> {
        if ids.is_empty() {
            return Ok((Vec::new(), Vec::new(), HashMap::new()));
        }
        let tree = Tree::of(group.depends.iter().map(String::as_str));
        let batch = self.loader().load(model, ids, &tree, false).await?;
        // Read here because the call takes the batch; only an install asks, so no request pays it.
        if self.mixed.is_some() {
            *mixes = mixed::found(self.registry, model, group, ids, &batch);
        }
        let call = Call::new(
            &group.function,
            batch,
            Expect::Columns(specs(group, model)?),
        )
        .params(json!({}));
        let Output::Columns(result) = self
            .runtime
            .call(self.tx.tenant().0, &group.module, call)
            .await?
        else {
            return Err(contract(
                &group.module,
                &group.function,
                model,
                "",
                "no columns",
            ));
        };
        let columns: Vec<Ident> = group
            .fields
            .iter()
            .filter_map(|f| model.field(f).and_then(|f| f.column()).cloned())
            .collect();
        let current = self.current(model, &columns, ids).await?;
        let mut rows = Vec::new();
        for (i, &id) in ids.iter().enumerate() {
            let next: Vec<Option<Value>> = returned(group, model, &result, i)?
                .into_iter()
                .map(|(_, v)| v)
                .collect();
            let now = current.get(&id);
            let same = now.is_some_and(|now| {
                next.iter()
                    .zip(now)
                    .all(|(a, b)| values::same(a.as_ref(), b.as_ref()))
            });
            if !same {
                rows.push((id, next));
            }
        }
        Ok((columns, rows, current))
    }

    /// Writes `rows` (values in `columns` order, the fields of `group`) over their stored values
    /// `current`; returns the rows written and, for a currency column the group writes, their
    /// [`Refit`]s.
    async fn write(
        &self,
        model: &Model,
        group: &Group,
        columns: Vec<Ident>,
        rows: Vec<(i64, Vec<Option<Value>>)>,
        current: &HashMap<i64, Vec<Option<Value>>>,
        refitting: Refitting,
    ) -> Result<(Vec<i64>, Vec<Refit>), LogicFault> {
        let changed: Vec<i64> = rows.iter().map(|r| r.0).collect();
        let (filter, targets) = self.free_refs(model, &columns, &rows, current)?;
        // Computed money goes through the fit in the same statement (docs/decisions.md 7.20 part 4).
        // A group writing a currency defers each amount it leaves out that this settle may still
        // recompute, so its re-fit judges the value the recompute leaves (#940). The last settle
        // runs after every op of the write, so what is still to come is this write itself: the
        // other fields of the group, which set off their watches once it is done (noted after it).
        // A settle before the last op cannot tell what a later op writes, so it defers them all.
        let at = model.handle();
        let sets_off = |m: ModelRef, triggers: &BTreeSet<String>| {
            m == at && group.fields.iter().any(|f| triggers.contains(f))
        };
        let (money, deferred) = match refitting {
            Refitting::Settled => zn_engine::money::fits_deferring(
                self.registry,
                model,
                &columns,
                zn_engine::money::Write::Update,
                |f| self.may_recompute(at, &f.name, &changed, sets_off),
            ),
            Refitting::Waiting => {
                zn_engine::money::fits_deferring_every(self.registry, model, &columns)
            }
        }
        .map_err(|r| LogicFault::Value {
            model: model.id.clone(),
            field: String::new(),
            message: format!("{}: {r:?}", r.code()),
        })?;
        let refits = {
            let written: Vec<(i64, &[Option<Value>])> =
                rows.iter().map(|(id, r)| (*id, r.as_slice())).collect();
            refit_rows(model, &columns, &written, &deferred)
        };
        let written = self
            .tx
            .update(&Update {
                tenant: self.tx.tenant(),
                from: TableRef {
                    table: model.table.clone(),
                    alias: ident(ROOT_ALIAS)?,
                },
                columns,
                computed: Vec::new(),
                rows,
                filter: filter.clone(),
                old: Vec::new(),
                money,
            })
            .await
            .map_err(|e| money_fault(model, e))?;
        // A row left out points at a record being deleted, or was deleted meanwhile by another
        // transaction (a silent skip, as without the check): one statement, on this path only, tells.
        if let Some(first) = targets.first()
            && usize::try_from(written).ok() != Some(changed.len())
            && frozen_now(self.tx, model, &changed, filter).await?
        {
            return Err(LogicFault::Deleting {
                model: model.id.clone(),
                target: first.target.clone(),
                checked: targets,
            });
        }
        Ok((changed, refits))
    }

    /// The stored values of `columns` of the rows `ids`. When the write meets delete jobs, the
    /// same one statement also probes every row ([`Effects::relied`]): a row a job in the phase
    /// relies on is [`LogicFault::Relied`], whether or not its value changes, since its inputs did.
    async fn current(
        &self,
        model: &Model,
        columns: &[Ident],
        ids: &[i64],
    ) -> Result<HashMap<i64, Vec<Option<Value>>>, LogicFault> {
        if self.jobs {
            return self.relied(model, columns, ids).await;
        }
        let mut select = vec![col(&ident("id")?)?];
        for c in columns {
            select.push(col(c)?);
        }
        let rows = self
            .tx
            .select(&Select {
                tenant: self.tx.tenant(),
                from: TableRef {
                    table: model.table.clone(),
                    alias: ident(ROOT_ALIAS)?,
                },
                columns: select,
                filter: Cond::In {
                    col: col(&ident("id")?)?,
                    values: ids.iter().map(|&i| Value::Int(i)).collect(),
                    negated: false,
                },
                order: vec![],
                limit: None,
                offset: None,
            })
            .await
            .map_err(LogicFault::db(format!("reading {}", model.id)))?;
        Ok(rows
            .into_iter()
            .filter_map(|mut r| match r.first() {
                Some(Some(Value::Int(id))) => {
                    let id = *id;
                    r.remove(0);
                    Some((id, r))
                }
                _ => None,
            })
            .collect())
    }

    /// Checks logic constraint `index` of `model` on `ids`.
    async fn check(
        &self,
        model: &Model,
        index: usize,
        ids: &[i64],
    ) -> Result<Vec<Broken>, LogicFault> {
        let Some(Constraint::Logic {
            function, depends, ..
        }) = model.constraints.get(index)
        else {
            return Ok(Vec::new());
        };
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let module = model.origin.module.as_str();
        let tree = Tree::of(depends.iter().map(String::as_str));
        let batch = if self.jobs {
            self.unrelied(model, ids, &tree).await?
        } else {
            self.loader().load(model, ids, &tree, false).await?
        };
        let call = Call::new(function, batch, Expect::Violations).params(self.params.clone());
        let Output::Violations(found) = self.runtime.call(self.tx.tenant().0, module, call).await?
        else {
            return Err(contract(module, function, model, "", "no violations list"));
        };
        found
            .into_iter()
            .map(|v| {
                let id = ids.get(v.row).copied().ok_or_else(|| {
                    contract(
                        module,
                        function,
                        model,
                        "",
                        "a violation names a row out of range",
                    )
                })?;
                Ok(Broken {
                    model: model.handle(),
                    constraint: index,
                    id,
                    field: v.field,
                    message: v.message,
                })
            })
            .collect()
    }

    // ── Loads within the input budget (RT-5) ──

    /// The trusted loader of this write's computes and constraints, within the engine's input
    /// limit.
    fn loader(&self) -> Loader<'_> {
        Loader {
            tx: self.tx,
            registry: self.registry,
            visible: &Trusted,
            input_bytes: self.runtime.input_bytes(),
            hidden: self.jobs,
        }
    }
}

// ── Notes taken back (a write run that goes op by op, docs/decisions.md 2.3 "Writes in runs") ──

/// Due rows by the owner's compute group.
type DueGroups<O> = BTreeMap<(O, usize), BTreeSet<i64>>;

/// A row a note made due, with what it is due for.
type Noted<O> = (Target, O, i64);

/// What is due, per owner model and group or constraint, and what notes made due since a mark.
#[derive(Debug)]
struct Dues<O> {
    computes: BTreeMap<(O, usize), BTreeSet<i64>>,
    constraints: BTreeMap<(O, usize), BTreeSet<i64>>,
    /// The rows notes made due since [`Dues::mark`] that were not due before, while recorded.
    noted: Option<Vec<Noted<O>>>,
}

impl<O> Default for Dues<O> {
    fn default() -> Self {
        Self {
            computes: BTreeMap::new(),
            constraints: BTreeMap::new(),
            noted: None,
        }
    }
}

impl<O: Ord + Copy> Dues<O> {
    /// Makes `owners` of `owner` due for `target`, recording those not due yet while marked.
    fn add(&mut self, target: Target, owner: O, owners: BTreeSet<i64>) {
        let due = match target {
            Target::Compute(i) => self.computes.entry((owner, i)).or_default(),
            Target::Constraint(i) => self.constraints.entry((owner, i)).or_default(),
        };
        let fresh = due_add(due, owners, self.noted.is_some());
        if let Some(noted) = &mut self.noted {
            noted.extend(fresh.into_iter().map(|id| (target, owner, id)));
        }
    }

    /// Takes out what is due of the lowest `rank` among the computes of `only`, with that rank; the
    /// others stay due. `None` when none of `only` is due. Linear in the groups due.
    fn take_lowest(
        &mut self,
        only: Only<'_, O>,
        rank: impl Fn((O, usize)) -> usize,
    ) -> Option<(usize, DueGroups<O>)> {
        let ranked = || {
            self.computes
                .keys()
                .filter(|k| only.holds(k))
                .map(|&k| (rank(k), k))
        };
        let lowest = ranked().map(|(r, _)| r).min()?;
        let keys: Vec<(O, usize)> = ranked()
            .filter(|&(r, _)| r == lowest)
            .map(|(_, k)| k)
            .collect();
        let taken = keys
            .iter()
            .filter_map(|key| self.computes.remove_entry(key))
            .collect();
        Some((lowest, taken))
    }

    /// Whether a compute of `only` is due.
    fn any(&self, only: Only<'_, O>) -> bool {
        !self.computes.is_empty()
            && match only {
                Only::Every => true,
                Only::Groups(groups) => groups.iter().any(|key| self.computes.contains_key(key)),
            }
    }

    fn mark(&mut self) {
        self.noted = Some(Vec::new());
    }

    fn keep(&mut self) {
        self.noted = None;
    }

    fn undo(&mut self) {
        for (target, owner, id) in self.noted.take().unwrap_or_default() {
            match target {
                Target::Compute(i) => forget(&mut self.computes, &(owner, i), id),
                Target::Constraint(i) => forget(&mut self.constraints, &(owner, i), id),
            }
        }
    }
}

impl Effects<'_> {
    /// From now on records the rows [`Effects::note`] and [`Effects::deleting`] make due that were
    /// not due yet, so [`Effects::undo`] can take exactly them back. A mark set again starts over.
    /// Every path after a mark must end in [`Effects::keep`] or [`Effects::undo`], or the next note
    /// keeps recording.
    pub fn mark(&mut self) {
        self.dues.mark();
    }

    /// Stops recording: what the notes since [`Effects::mark`] made due stays due.
    pub fn keep(&mut self) {
        self.dues.keep();
    }

    /// Takes back what the notes since [`Effects::mark`] made due, so what is due is what it was
    /// at the mark (a write undone by a rollback to a savepoint taken before it), and stops
    /// recording. Without a mark it changes nothing.
    pub fn undo(&mut self) {
        self.dues.undo();
    }
}

/// Adds `owners` to `due`; when `fresh`, returns those `due` did not hold yet, else nothing.
fn due_add(due: &mut BTreeSet<i64>, owners: BTreeSet<i64>, fresh: bool) -> Vec<i64> {
    if fresh {
        owners.into_iter().filter(|id| due.insert(*id)).collect()
    } else {
        due.extend(owners);
        Vec::new()
    }
}

/// Takes `id` out of the rows due under `key`, and `key` out with its last row.
fn forget<K: Ord>(due: &mut BTreeMap<K, BTreeSet<i64>>, key: &K, id: i64) {
    if let Some(rows) = due.get_mut(key) {
        rows.remove(&id);
        if rows.is_empty() {
            due.remove(key);
        }
    }
}

// ── What a delete reaches | docs/decisions.md 2.2 "On the write path, as built" ──

/// What the rows under one tag of a delete's walk are: rows deleted with the roots, or rows whose
/// reference the delete empties.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Meaning {
    Deleted(ModelRef),
    Emptied(ModelRef, String),
}

/// The edges of a delete of `root` rows, from the plan's incoming references (each read once per
/// model reached): every `cascade` reference into a model the delete reaches, followed on, and
/// every `set_null` one, read one level deep. Tag `i` means `meanings[i]`; the root is tag 0
/// ([`Reach::ROOT`]). `restrict` references are left to the database, which refuses the delete. A
/// `ref_many` link row goes with either side, and a deleted row's own note already makes due every
/// owner that reads through a link (its watch walks back over the link table), so the link tables
/// add nothing to note.
fn reach_edges(plan: &Plan, root: ModelRef) -> Result<(Vec<ReachEdge>, Vec<Meaning>), LogicFault> {
    let mut meanings = vec![Meaning::Deleted(root)];
    let mut tags: HashMap<ModelRef, i64> = HashMap::from([(root, Reach::ROOT)]);
    let mut edges = Vec::new();
    let mut i = 0;
    while let Some(Meaning::Deleted(target)) = meanings.get(i).cloned() {
        let from = tag_number(i)?;
        i += 1;
        for inc in plan.incoming(target) {
            let tag = match inc.on_delete {
                OnDelete::Restrict => continue,
                OnDelete::Cascade => {
                    if let Some(tag) = tags.get(&inc.from) {
                        *tag
                    } else {
                        meanings.push(Meaning::Deleted(inc.from));
                        let tag = next_tag(&meanings)?;
                        tags.insert(inc.from, tag);
                        tag
                    }
                }
                OnDelete::SetNull => {
                    meanings.push(Meaning::Emptied(inc.from, inc.field.clone()));
                    next_tag(&meanings)?
                }
            };
            edges.push(ReachEdge {
                from,
                table: inc.table.clone(),
                column: inc.column.clone(),
                pick: ident("id")?,
                tag,
            });
        }
        // Emptied tags are never left from: skip past them to the next model reached.
        while matches!(meanings.get(i), Some(Meaning::Emptied(..))) {
            i += 1;
        }
    }
    Ok((edges, meanings))
}

/// Tag `i` as the walk numbers it.
fn tag_number(i: usize) -> Result<i64, LogicFault> {
    i64::try_from(i).map_err(|_| LogicFault::Value {
        model: String::new(),
        field: String::new(),
        message: "more tags than a delete's walk can number".into(),
    })
}

/// The tag of the meaning pushed last.
fn next_tag(meanings: &[Meaning]) -> Result<i64, LogicFault> {
    tag_number(meanings.len().saturating_sub(1))
}

/// The tags of a walk's deleted models a `ref_many` link targets, past the roots (which are always
/// locked): their rows' link rows go with them by the database's cascade, so the walk's lock takes
/// them too ([`Reach::locked`], #741).
fn linked_tags(plan: &Plan, meanings: &[Meaning]) -> Result<Vec<i64>, LogicFault> {
    let mut tags = Vec::new();
    for (i, meaning) in meanings.iter().enumerate().skip(1) {
        if let Meaning::Deleted(m) = meaning
            && plan.linked(*m)
        {
            tags.push(tag_number(i)?);
        }
    }
    Ok(tags)
}

// ── Computed references to records being deleted | docs/decisions.md 2.2 "Deletes too big for one request" ──

impl Effects<'_> {
    /// From now on a recompute's write refuses a computed reference it newly points at a record a
    /// delete job is deleting ([`LogicFault::Deleting`]): the check rides in the write's own filter,
    /// no statement more. The server's writers set it, and so does the install's shipped load for
    /// a tenant that is not held, which passes the tenant over on the refusal (docs/decisions.md
    /// 2.2 "Deletes too big for one request").
    pub fn frozen_refs(&mut self) {
        self.frozen_refs = true;
    }

    /// The filter of a recompute's write of `rows` (values in `columns` order) over `current`: that
    /// no reference column it changes points at a record being deleted, with each such column's
    /// new targets, or `TRUE` and none when there is nothing to check (also while
    /// [`Effects::frozen_refs`] is off).
    fn free_refs(
        &self,
        model: &Model,
        columns: &[Ident],
        rows: &[(i64, Vec<Option<Value>>)],
        current: &HashMap<i64, Vec<Option<Value>>>,
    ) -> Result<(Cond, Vec<Checked>), LogicFault> {
        if !self.frozen_refs {
            return Ok((Cond::True, Vec::new()));
        }
        ref_checks(self.registry, model, columns, rows, current)
    }
}

/// Whether a write of rows `ids` of `model`, filtered by `free` (a [`ref_checks`] condition),
/// fell short because a record it points at is being deleted: one of the rows still exists and
/// `free` does not hold. One statement, sent only on the short path (the server's writes through
/// [`Effects`], the install's shipped records).
///
/// # Errors
/// [`LogicFault::Db`] reading `model`.
pub async fn frozen_now(
    tx: &Tx,
    model: &Model,
    ids: &[i64],
    free: Cond,
) -> Result<bool, LogicFault> {
    let found = tx
        .select(&Select {
            tenant: tx.tenant(),
            from: TableRef {
                table: model.table.clone(),
                alias: ident(ROOT_ALIAS)?,
            },
            columns: vec![col(&ident("id")?)?],
            filter: Cond::And(vec![
                Cond::In {
                    col: col(&ident("id")?)?,
                    values: ids.iter().map(|&i| Value::Int(i)).collect(),
                    negated: false,
                },
                Cond::Not(Box::new(free)),
            ]),
            order: vec![],
            limit: Some(1),
            offset: None,
        })
        .await
        .map_err(LogicFault::db(format!("reading {}", model.id)))?;
    Ok(!found.is_empty())
}

/// A reference column's new targets that a write checks: the target model's id and table and the
/// ids it newly points at (distinct, ascending). The install keeps them for a tenant it passed over,
/// so its next visit waits until none of them is being deleted (docs/decisions.md 5 "The data
/// half"). Ids, never a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    pub target: String,
    pub table: Ident,
    pub ids: Vec<i64>,
}

/// [`Effects::free_refs`] once it is on: one probe per reference column of `model` among `columns`
/// whose new targets are not empty, over the table of the column's target model, with each such
/// column's targets in column order. Public for the install's recompute pages, which write stored
/// computes without an [`Effects`] and ride the same filter in their `UPDATE` (docs/decisions.md
/// 2.2 "Deletes too big for one request").
///
/// # Errors
/// [`LogicFault::Value`] for a table name the check cannot render.
pub fn ref_checks<S: std::hash::BuildHasher>(
    registry: &Registry,
    model: &Model,
    columns: &[Ident],
    rows: &[(i64, Vec<Option<Value>>)],
    current: &HashMap<i64, Vec<Option<Value>>, S>,
) -> Result<(Cond, Vec<Checked>), LogicFault> {
    let mut checks = Vec::new();
    let mut checked = Vec::new();
    for (i, column) in columns.iter().enumerate() {
        let Some(target) = checked_target(registry, model, column) else {
            continue;
        };
        let ids = new_targets(rows, current, i);
        if ids.is_empty() {
            continue;
        }
        checks.push(
            zn_sql::cascade::free_targets(&target.table, &ids).map_err(|e| LogicFault::Value {
                model: model.id.clone(),
                field: column.as_str().to_owned(),
                message: e.to_string(),
            })?,
        );
        checked.push(Checked {
            target: target.id.clone(),
            table: target.table.clone(),
            ids,
        });
    }
    let filter = if checks.is_empty() {
        Cond::True
    } else {
        Cond::And(checks)
    };
    Ok((filter, checked))
}

/// The distinct ids column `i` of `rows` newly points at: a value that differs from the row's
/// `current` one (an unchanged reference is never checked).
fn new_targets<S: std::hash::BuildHasher>(
    rows: &[(i64, Vec<Option<Value>>)],
    current: &HashMap<i64, Vec<Option<Value>>, S>,
    i: usize,
) -> Vec<i64> {
    let ids: BTreeSet<i64> = rows
        .iter()
        .filter_map(|(id, next)| {
            let Some(Some(Value::Int(t))) = next.get(i) else {
                return None;
            };
            let old = current
                .get(id)
                .and_then(|now| now.get(i))
                .and_then(Option::as_ref);
            (old != Some(&Value::Int(*t))).then_some(*t)
        })
        .collect();
    ids.into_iter().collect()
}

// ── Settle pages | docs/decisions.md 2.2 "Settle pages" ──

/// Where a write runs, which its settle halvings count under (rule 20): the server reports the
/// request and job lanes (`zn_settle_halvings_total`), the install its own report. Which faults
/// halve does not depend on the lane ([`halves`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Halving {
    /// A request (the default).
    #[default]
    Request,
    /// A job's write (a schedule's page).
    Job,
    /// The install's shipped load.
    Install,
}

/// A settle page's fault, by whether the page's `UPDATE` had run.
#[derive(Debug)]
enum PageFault {
    /// Before the write (the load, the call, the read of the stored values, or a check, which
    /// writes nothing): a smaller page may succeed.
    Unwritten(LogicFault),
    /// The write or after it: the page's rows may hold their new values, so a smaller page would
    /// find them unchanged and never mark what depends on them due. Never halved.
    Written(LogicFault),
    /// Before the write, for a total whose rows mix currencies while a compute that may still bring
    /// them together is to run: the page is put back whole, never halved.
    Waits(LogicFault),
}

/// Whether a settle page that failed with `fault` is tried again at half its ids, `room` telling
/// whether the deadline of the request or job the write runs within is still ahead (always on
/// the install, which runs within none). A fault of size always halves: the logic input limit
/// (`ZN-L612`), the answer memory (`ZN-S335`) and the engine's memory (`ZN-L602`). The call's
/// deadline (`ZN-L601`, or `ZN-L609` when the caller's own timer at the same instant answers
/// first) halves only while there is room: a call cut at the request's own deadline leaves none,
/// so no smaller page could finish either; one cut at the shorter logic deadline
/// (`ZN_LOGIC_DEADLINE_MS`) inside a longer request does. Nothing else halves, and nothing after
/// a page's write.
fn halves(fault: &PageFault, room: bool) -> bool {
    let PageFault::Unwritten(fault) = fault else {
        return false;
    };
    match fault {
        LogicFault::Budget { .. }
        | LogicFault::Db {
            error: zn_sql::DbError::AnswerMemory { .. },
            ..
        } => true,
        LogicFault::Logic { error, .. } => match error.code {
            LogicCode::InputBudget | LogicCode::Memory => true,
            LogicCode::Timeout | LogicCode::Expired => room,
            _ => false,
        },
        LogicFault::Db { .. }
        | LogicFault::Value { .. }
        | LogicFault::Deleting { .. }
        | LogicFault::Relied { .. }
        | LogicFault::Money { .. }
        | LogicFault::Marked
        | LogicFault::Kept { .. } => false,
    }
}

impl PageFault {
    fn into_fault(self) -> LogicFault {
        match self {
            Self::Unwritten(f) | Self::Written(f) | Self::Waits(f) => f,
        }
    }
}

/// A group's computed page before its write: the columns, the rows whose values changed (values
/// in column order) and the stored values of the page.
type Computed = (
    Vec<Ident>,
    Vec<(i64, Vec<Option<Value>>)>,
    HashMap<i64, Vec<Option<Value>>>,
);

/// The pages of one group's due ids (sorted): `size` ids at a time, smaller once a page is halved,
/// and kept that small for the rest of the group.
struct Pager<'i> {
    ids: &'i [i64],
    start: usize,
    size: usize,
}

impl<'i> Pager<'i> {
    fn new(ids: &'i [i64], size: u32) -> Self {
        Self {
            ids,
            start: 0,
            size: usize::try_from(size.max(1)).unwrap_or(usize::MAX),
        }
    }

    /// The page to run now, `None` once every id ran.
    fn next(&self) -> Option<&'i [i64]> {
        let ids = self.ids;
        let rest = ids.get(self.start..).filter(|r| !r.is_empty())?;
        rest.get(..self.size.min(rest.len()))
    }

    /// The page from [`Pager::next`] ran: the next one starts after it.
    fn done(&mut self) {
        let ran = self.size.min(self.ids.len().saturating_sub(self.start));
        self.start += ran;
    }

    /// Halves the pages after a page whose `live` ids (those that still exist) failed: `false`
    /// when it held one live row or none, which no smaller page can help.
    fn halve(&mut self, live: usize) -> bool {
        if live <= 1 {
            return false;
        }
        let ran = self.size.min(self.ids.len().saturating_sub(self.start));
        self.size = (ran / 2).max(1);
        true
    }
}

impl Effects<'_> {
    /// Sets the due ids one settle page recomputes or checks (`ZN_RECOMPUTE_PAGE`, at least 1).
    pub fn recompute_page(&mut self, rows: u32) {
        self.page = rows.max(1);
    }

    /// Sets the lane this write's settle halvings count under: where it runs.
    pub fn halving(&mut self, lane: Halving) {
        self.halving = lane;
    }

    /// The settle pages this write tried again at half their ids so far (the install reports them
    /// per tenant, a job on its line).
    #[must_use]
    pub fn halvings(&self) -> u64 {
        self.halvings
    }

    /// After a settle page failed with `fault`: `Ok` when the page is tried again at half its ids
    /// (counted, rule 20), else the fault. Only a fault before the page's `UPDATE` halves
    /// ([`halves`]), so nothing written is ever tried again.
    fn halve(
        &mut self,
        pages: &mut Pager<'_>,
        live: usize,
        fault: PageFault,
    ) -> Result<(), LogicFault> {
        if halves(&fault, crate::runtime::deadline_ahead()) && pages.halve(live) {
            self.runtime.halved(self.halving);
            self.halvings += 1;
            return Ok(());
        }
        Err(fault.into_fault())
    }
}

// ── A delete's walk, counted for its charge and metrics | #743 ──

/// What one delete's walk read: the rows of its last try (the settled one when it settled) and the
/// pages of all its tries, every declare and fetch, the empty last page included.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Walked {
    rows: u64,
    pages: u32,
}

impl Walked {
    /// A try begins: its rows start from none, the pages before it stay.
    fn retry(&mut self) {
        self.rows = 0;
    }

    /// A page of `n` rows read.
    fn page(&mut self, n: usize) {
        self.rows = self
            .rows
            .saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
        self.pages = self.pages.saturating_add(1);
    }
}

impl Effects<'_> {
    /// Walks `reach` at most [`WALK_TRIES`] times until a walk settles ([`Effects::deleting`]),
    /// judging and noting every page and counting it in `walked` as it goes, so a walk that fails is
    /// counted up to where it failed. A walk made again is judged again: it may hold rows attached
    /// meanwhile.
    async fn walk_reach(
        &mut self,
        model: ModelRef,
        reach: &Reach,
        (meanings, kept): (&[Meaning], &Kept<'_>),
        walked: &mut Walked,
    ) -> Result<(), LogicFault> {
        let page = self.reach_page.max(1);
        let mut read_first = judged_tags(meanings, kept)?;
        read_first.extend(owner_tags(self.registry, self.plan, &reach.edges, meanings));
        if !crate::zz("no-emptied-tags") {
            read_first.extend(emptied_tags(self.plan, meanings)?);
        }
        read_first.sort_unstable();
        read_first.dedup();
        for attempt in 1..=WALK_TRIES {
            walked.retry();
            let (cursor, mut rows) = self
                .tx
                .declare_reach_judged(reach, &read_first, page)
                .await
                .map_err(LogicFault::db("walking a delete"))?;
            let mut read = zn_sql::render::Tally::default();
            loop {
                walked.page(rows.len());
                read += cursor.counted(&rows);
                self.hold_page(&cursor, meanings, &read_first, &rows)
                    .await?;
                self.judge(reach, meanings, kept, &rows).await?;
                self.noted(model, meanings, &rows).await?;
                if rows.len() < page as usize {
                    break;
                }
                rows = self
                    .tx
                    .fetch_reach(&cursor, page)
                    .await
                    .map_err(LogicFault::db("walking a delete"))?;
            }
            let settled = cursor.settled(read);
            self.tx
                .park_reach(cursor)
                .await
                .map_err(LogicFault::db("walking a delete"))?;
            if settled {
                return Ok(());
            }
            if attempt < WALK_TRIES {
                self.tx.walk_redone();
            }
        }
        Err(LogicFault::Db {
            step: "walking a delete".to_owned(),
            error: self.tx.walk_refused(WALK_TRIES),
        })
    }
}

// ── the reference columns a write checks against delete jobs | review of #832 ──

/// The model `column` of `model` points at when it is a reference whose target the registry
/// holds: a column [`ref_checks`] checks.
fn checked_target<'r>(registry: &'r Registry, model: &Model, column: &Ident) -> Option<&'r Model> {
    model
        .fields()
        .iter()
        .find(|f| f.column() == Some(column))
        .filter(|f| matches!(f.kind, FieldKind::Ref { .. }))
        .and_then(|f| f.target)
        .and_then(|t| registry.get(t))
}

/// How many of `columns` [`ref_checks`] may check, each at most one `free_targets` condition (two
/// binds): what a page write reserves of its binds before it sizes its chunks.
#[must_use]
pub fn checked_columns(registry: &Registry, model: &Model, columns: &[Ident]) -> usize {
    columns
        .iter()
        .filter(|c| checked_target(registry, model, c).is_some())
        .count()
}

// ── Outside writes meet the delete job | #833 step 4, docs/decisions.md 2.2 part 3b ──

impl Effects<'_> {
    /// From now on this write meets the delete jobs of its tenant (docs/decisions.md 2.2, part 3b).
    /// Its settle locks each page's due rows (`FOR NO KEY UPDATE`, id order) before it loads them,
    /// and probes every one of them in a later statement: a row a job in `zn_sql::cascade::PHASE`
    /// relies on refuses the write ([`LogicFault::Relied`], `409 ZN-H446`), whether or not its value
    /// changes. Its computes and constraints read the records of a job past its point of no return,
    /// and the rows that go with them, as gone ([`Loader::hidden`]; a create's computes through
    /// [`crate::Create::jobs`]). Requests, actions and schedules set it; the install never. Every
    /// lock and probe rides in a statement settle sends anyway, with or without a job; only a
    /// constraint that reads no own column of its model sends one more, its root read.
    pub fn meets_jobs(&mut self) {
        self.jobs = true;
    }

    /// The stored values of `columns` of the rows `ids`, which [`Effects::existing`] locked, read in
    /// one statement with the `ZN-H446` probe ([`Tx::reliance`]): a row a job relies on is
    /// [`LogicFault::Relied`].
    async fn relied(
        &self,
        model: &Model,
        columns: &[Ident],
        ids: &[i64],
    ) -> Result<HashMap<i64, Vec<Option<Value>>>, LogicFault> {
        let rows = self
            .tx
            .reliance(&reliance(self.tx.tenant(), model, columns, ids)?)
            .await
            .map_err(LogicFault::db(format!("reading {}", model.id)))?;
        if let Some(job) = rows.iter().find_map(|r| r.job) {
            return Err(LogicFault::Relied {
                model: model.id.clone(),
                job: Some(job),
            });
        }
        Ok(rows.into_iter().map(|r| (r.id, r.values)).collect())
    }

    /// The batch of a constraint's `tree` for the rows `ids`, which [`Effects::existing`] locked,
    /// loaded only when no job in the phase relies on any of them: the root rows are read with the
    /// `ZN-H446` probe ([`Loader::locked`] under [`NotRelied`]), a statement after the lock. A row it
    /// leaves out is relied on (it cannot be gone: it is locked), and one more read names the job
    /// for the log, on that path only.
    async fn unrelied(
        &self,
        model: &Model,
        ids: &[i64],
        tree: &Tree,
    ) -> Result<zn_runtime::Batch, LogicFault> {
        let probe = Cond::Cascade(Box::new(CascadeTerm::NotRelied(NotRelied {
            table: model.table.clone(),
            id: col(&ident("id")?)?,
            own_job: None,
        })));
        let lock = (RowLock::NoKeyUpdate, &probe);
        match self.loader().locked(model, ids, tree, lock).await? {
            Locked::Loaded(batch) => Ok(batch),
            Locked::Left(left) => {
                let rows = self
                    .tx
                    .reliance(&reliance(self.tx.tenant(), model, &[], &left)?)
                    .await
                    .map_err(LogicFault::db(format!("reading {}", model.id)))?;
                Err(LogicFault::Relied {
                    model: model.id.clone(),
                    job: rows.iter().find_map(|r| r.job),
                })
            }
        }
    }
}

/// The reliance read of the rows `ids` of `model` with their `columns`, outside any job.
fn reliance(
    tenant: zn_sql::query::TenantId,
    model: &Model,
    columns: &[Ident],
    ids: &[i64],
) -> Result<Reliance, LogicFault> {
    Ok(Reliance {
        tenant,
        from: TableRef {
            table: model.table.clone(),
            alias: ident(ROOT_ALIAS)?,
        },
        columns: columns.iter().map(col).collect::<Result<_, _>>()?,
        ids: ids.to_vec(),
        own_job: None,
        filter: Cond::True,
    })
}

// ── Computed money that does not fit (docs/decisions.md 7.20 part 4, MO2b) ──

/// A failed write of computed values of `model`: a money refusal as [`LogicFault::Money`] naming
/// the field its index points at, anything else as the write's database error.
fn money_fault(model: &Model, error: zn_sql::DbError) -> LogicFault {
    match &error {
        zn_sql::DbError::Money { at, .. } => LogicFault::Money {
            model: model.id.clone(),
            field: at
                .and_then(|at| zn_engine::money::fitted(model, at))
                .map(|f| f.name.clone()),
            error,
        },
        _ => LogicFault::db(format!("writing {}", model.id))(error),
    }
}

// ── A currency switch's re-fits after the recomputes (docs/decisions.md 7.20 part 4, #912) ──

/// The re-fits of one currency column of one model waiting for the settle: per row, its currency
/// as the write left it and the money columns still to fit.
#[derive(Debug, Default)]
struct Pending {
    fits: Vec<Fit>,
    rows: BTreeMap<i64, (Option<Value>, BTreeSet<Ident>)>,
}

/// One update [`Effects::refit_left`] sends: the model, its currency column, the fits and the
/// rows (each its id and its currency as a one-value row).
type Left<O> = (O, Ident, Vec<Fit>, Vec<(i64, Vec<Option<Value>>)>);

/// Every deferred re-fit of a write, by model and currency column (generic only so a unit test
/// needs no registry).
#[derive(Debug)]
struct Refits<O = ModelRef>(BTreeMap<(O, Ident), Pending>);

impl<O: Ord + Copy> Refits<O> {
    fn new() -> Self {
        Self(BTreeMap::new())
    }

    /// The recompute wrote `columns` of `model` on `ids`: their new values went through the fit,
    /// so those columns of those rows have nothing left to re-fit.
    fn written(&mut self, model: O, columns: &[&Ident], ids: &[i64]) {
        if self.0.is_empty() {
            return;
        }
        for ((m, _), pending) in &mut self.0 {
            if *m != model {
                continue;
            }
            for id in ids {
                if let Some((_, left)) = pending.rows.get_mut(id) {
                    left.retain(|c| !columns.contains(&c));
                }
            }
            pending.rows.retain(|_, (_, left)| !left.is_empty());
        }
    }

    /// [`Effects::refit_update`] on the waiting re-fits, for one currency column.
    fn add(&mut self, model: O, currency: &Ident, rows: &[(i64, Option<Value>)], fits: &[Fit]) {
        let key = (model, currency.clone());
        if fits.is_empty() {
            if let Some(pending) = self.0.get_mut(&key) {
                for (id, value) in rows {
                    if let Some((v, _)) = pending.rows.get_mut(id) {
                        v.clone_from(value);
                    }
                }
            }
            return;
        }
        let pending = self.0.entry(key).or_default();
        for fit in fits {
            if !pending.fits.iter().any(|f| f.column == fit.column) {
                pending.fits.push(fit.clone());
            }
        }
        for (id, value) in rows {
            let (v, left) = pending.rows.entry(*id).or_default();
            v.clone_from(value);
            left.extend(fits.iter().map(|f| f.column.clone()));
        }
    }

    /// Takes every waiting re-fit: per model and currency column with a row left, the fits of the
    /// columns some row still waits for, and each such row with its currency as one-value row.
    fn take(&mut self) -> Vec<Left<O>> {
        let mut out = Vec::new();
        for ((m, currency), pending) in std::mem::take(&mut self.0) {
            if pending.rows.is_empty() {
                continue;
            }
            let left: BTreeSet<&Ident> = pending.rows.values().flat_map(|(_, l)| l).collect();
            let fits: Vec<Fit> = pending
                .fits
                .iter()
                .filter(|f| left.contains(&f.column))
                .cloned()
                .collect();
            let rows = pending
                .rows
                .into_iter()
                .map(|(id, (value, _))| (id, vec![value]))
                .collect();
            out.push((m, currency, fits, rows));
        }
        out
    }
}

impl Effects<'_> {
    /// Whether this write may still recompute `field` of `model` on one of `ids` before its settle
    /// ends: its group is due for one of them, a group whose change reaches it (through any number
    /// of watches) is due for any row (due counts a group still to run in the settle's current
    /// round, #940), or a write still to come sets off a watch of those groups:
    /// `coming(model, triggers)` answers whether one writes a row of `model` (creates or deletes
    /// one, or writes one of `triggers`). `false` means the stored value is the final one, so a
    /// re-fit can judge it at once. Reads the plan alone, no statement: [`Plan::upstream`], in the
    /// size of what reaches the group, never of the registry.
    #[must_use]
    pub fn may_recompute(
        &self,
        model: ModelRef,
        field: &str,
        ids: &[i64],
        coming: impl Fn(ModelRef, &BTreeSet<String>) -> bool,
    ) -> bool {
        let Some(group) = self
            .plan
            .computes(model)
            .iter()
            .position(|g| g.fields.iter().any(|f| f == field))
        else {
            return false;
        };
        self.may_run(model, group, ids, coming)
    }

    /// Whether what the write did so far may still change what compute group `group` of `model`
    /// stores for one of `ids`: [`Effects::may_recompute`] for a group, with no write to come.
    #[must_use]
    pub fn unsettled(&self, model: ModelRef, group: usize, ids: &[i64]) -> bool {
        self.may_run(model, group, ids, |_, _| false)
    }

    /// [`Effects::may_recompute`] for compute group `group` of `model`.
    fn may_run(
        &self,
        model: ModelRef,
        group: usize,
        ids: &[i64],
        coming: impl Fn(ModelRef, &BTreeSet<String>) -> bool,
    ) -> bool {
        let start = (model, group);
        let due_for = |key: (ModelRef, usize)| {
            [&self.dues.computes, &self.round]
                .into_iter()
                .filter_map(move |dues| dues.get(&key))
        };
        if due_for(start).any(|due| ids.iter().any(|id| due.contains(id))) {
            return true;
        }
        let up = self.plan.upstream(model, group);
        let due = |key: &(ModelRef, usize)| {
            (*key != start || up.feeds_itself) && due_for(*key).any(|d| !d.is_empty())
        };
        up.reached.iter().any(due)
            || up
                .watches
                .iter()
                .any(|(at, watch)| coming(*at, &watch.triggers))
    }

    /// The re-fits no recompute settled: per model and currency column, one statement per settle
    /// page ([`Effects::recompute_page`] rows) re-fits each waiting row's money columns to its
    /// currency (`zn_money_fit`, the same check the switch's own statement makes). It touches only
    /// rows whose stored currency is still the one the write left ([`still_at`]), so it sets that
    /// column to what it holds: a row whose currency moved since (a recompute writing it, which
    /// re-fits its money in that write, or a `set_null` emptying it) is never moved back. Nothing
    /// is sent when no row waits.
    async fn refit_left(&mut self) -> Result<(), LogicFault> {
        let page = usize::try_from(self.page)
            .unwrap_or(usize::MAX)
            .clamp(1, zn_sql::render::MAX_ROW_IN_ROWS);
        for (m, currency, money, rows) in self.refits.take() {
            let model = model_of(self.registry, m)?;
            for chunk in rows.chunks(page) {
                let update = left_update(self.tx.tenant(), &model.table, &currency, &money, chunk)?;
                self.tx
                    .update(&update)
                    .await
                    .map_err(|e| money_fault(model, e))?;
            }
        }
        Ok(())
    }

    /// Hands the settle what an update of `columns` of `model` wrote to its currency columns, once
    /// its statement succeeded: per currency column it writes, each of `rows` (its id and values in
    /// `columns` order) with the value it gives that column, and the re-fits of `deferred` to that
    /// currency, left for the end of the settle's recomputes. A row whose column a recompute writes
    /// is fitted by that write, and every row left is re-fitted there in one statement per model
    /// and currency column, against its final stored value ([`Effects::refit_left`]). A currency
    /// column with no deferred re-fit is still handed over, so a row already waiting is re-fitted
    /// to its latest currency. Nothing for a model without money.
    pub fn refit_update(
        &mut self,
        model: &Model,
        columns: &[Ident],
        rows: &[(i64, &[Option<Value>])],
        deferred: &[Fit],
    ) {
        for (currency, rows, fits) in refit_rows(model, columns, rows, deferred) {
            self.refits.add(model.handle(), &currency, &rows, &fits);
        }
    }
}

/// The rows of `rows` (each its id and its currency as a one-value row) whose stored `currency`
/// column still holds that value: `(id, currency)` among the pairs, or the id among those left
/// without a currency and the column null.
fn still_at(currency: &Ident, rows: &[(i64, Vec<Option<Value>>)]) -> Result<Cond, LogicFault> {
    let id = col(&ident("id")?)?;
    let at = col(currency)?;
    let mut pairs = Vec::new();
    let mut empty = Vec::new();
    for (row, value) in rows {
        match value.first().cloned().flatten() {
            Some(v) => pairs.push(vec![Value::Int(*row), v]),
            None => empty.push(Value::Int(*row)),
        }
    }
    let mut any = Vec::new();
    if !pairs.is_empty() {
        any.push(Cond::RowIn {
            cols: vec![id.clone(), at.clone()],
            rows: pairs,
        });
    }
    if !empty.is_empty() {
        any.push(Cond::And(vec![
            Cond::In {
                col: id,
                values: empty,
                negated: false,
            },
            Cond::IsNull {
                col: at,
                negated: false,
            },
        ]));
    }
    Ok(match any.len() {
        1 => any.remove(0),
        _ => Cond::Or(any),
    })
}

/// The statement that re-fits one page of left rows of `table` ([`Effects::refit_left`]): sets
/// `currency` to the value each row's write left, only where the stored column still holds it
/// ([`still_at`]), and re-fits the `money` columns to it.
fn left_update(
    tenant: zn_sql::query::TenantId,
    table: &Ident,
    currency: &Ident,
    money: &[Fit],
    rows: &[(i64, Vec<Option<Value>>)],
) -> Result<Update, LogicFault> {
    Ok(Update {
        tenant,
        from: TableRef {
            table: table.clone(),
            alias: ident(ROOT_ALIAS)?,
        },
        columns: vec![currency.clone()],
        computed: Vec::new(),
        rows: rows.to_vec(),
        filter: still_at(currency, rows)?,
        old: Vec::new(),
        money: money.to_vec(),
    })
}

/// What an update hands [`Refits`] per currency column it writes: the column, each row with the
/// value it gives that column, and the deferred re-fits to that currency.
type Refit = (Ident, Vec<(i64, Option<Value>)>, Vec<Fit>);

/// The [`Refit`]s of an update of `columns` of `model` writing `rows`, given its `deferred`
/// re-fits ([`Effects::refit_update`]); none for a model without money, and no allocation then.
fn refit_rows(
    model: &Model,
    columns: &[Ident],
    rows: &[(i64, &[Option<Value>])],
    deferred: &[Fit],
) -> Vec<Refit> {
    let mut out: Vec<Refit> = Vec::new();
    for field in model.fields() {
        let FieldKind::Money { currency } = &field.kind else {
            continue;
        };
        let Some(column) = model.field(currency).and_then(|f| f.column()) else {
            continue;
        };
        let Some(at) = columns.iter().position(|c| c == column) else {
            continue;
        };
        if out.iter().any(|(c, ..)| c == column) {
            continue;
        }
        let values = rows
            .iter()
            .map(|(id, row)| (*id, row.get(at).cloned().flatten()))
            .collect();
        let fits = deferred
            .iter()
            .filter(|f| f.currency == *column)
            .cloned()
            .collect();
        out.push((column.clone(), values, fits));
    }
    out
}

// ── A settle before a delete | docs/decisions.md 2.3 "Writes in runs" ──

/// The compute groups a settle runs: every one, or those named, as (model, index in
/// [`Plan::computes`]).
#[derive(Debug, PartialEq, Eq)]
pub enum Only<'g, O = ModelRef> {
    Every,
    Groups(&'g BTreeSet<(O, usize)>),
}

// By hand: a derive would ask `O: Copy` for a reference.
impl<O> Clone for Only<'_, O> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<O> Copy for Only<'_, O> {}

impl<O: Ord> Only<'_, O> {
    /// Whether it names the group `key`.
    fn holds(self, key: &(O, usize)) -> bool {
        match self {
            Self::Every => true,
            Self::Groups(groups) => groups.contains(key),
        }
    }
}

/// What a recompute writing a currency does with the amounts it leaves out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refitting {
    /// Every op of the write is done: re-fit now what no recompute may still change.
    Settled,
    /// Ops may still come: every re-fit waits for the last settle, which judges what is stored then.
    Waiting,
}

impl Meaning {
    /// The model of the rows under this tag and what the delete does to them.
    fn change(&self) -> (ModelRef, Change) {
        match self {
            Self::Deleted(m) => (*m, Change::Deleted),
            Self::Emptied(m, field) => (*m, Change::Fields(BTreeSet::from([field.clone()]))),
        }
    }
}

/// How often a settle ran the rank it is at, in a row. What a rank writes makes due only its own loops
/// and higher ranks, so a rank left behind never comes back and the ranks need no total.
#[derive(Debug, Default)]
struct Runs {
    rank: Option<usize>,
    count: usize,
}

impl Runs {
    /// Counts a run of `rank`; `false` when it is one more than [`MAX_ROUNDS`] in a row.
    fn allow(&mut self, rank: usize) -> bool {
        if self.rank != Some(rank) {
            *self = Self {
                rank: Some(rank),
                count: 0,
            };
        }
        self.count += 1;
        self.count <= MAX_ROUNDS
    }
}

/// Whether `change` of rows of the model `watch` watches makes its owner rows due.
pub(crate) fn applies(watch: &Watch, change: &Change) -> bool {
    match change {
        // A new row's own computes ran before the insert, except on what only the insert gives it
        // (system columns: `id`, `created_at`, ...).
        Change::Created => {
            !(watch.hops.is_empty()
                && matches!(watch.target, Target::Compute(_))
                && !watch.triggers.iter().any(|t| system_encoding(t).is_some()))
        }
        Change::Deleted => !watch.hops.is_empty(),
        Change::Fields(fields) => fields.iter().any(|f| watch.triggers.contains(f)),
    }
}

/// Whether deleting rows of `model` can set off one of `watches` (each with the model it watches),
/// by the rows it deletes, those the database deletes with them or the references it empties: the
/// notes of [`Effects::deleting`], read from the plan alone. Then a delete can change a value those
/// watches keep, so deletes whose rule reads it are judged one by one. In the size of what the
/// delete reaches and of `watches`.
///
/// # Errors
/// More models reached than a walk can number, or a name that is no column.
pub fn delete_sets_off(
    plan: &Plan,
    model: ModelRef,
    watches: &[(ModelRef, &Watch)],
) -> Result<bool, LogicFault> {
    if watches.is_empty() {
        return Ok(false);
    }
    let (_, meanings) = reach_edges(plan, model)?;
    let mut changes: HashMap<ModelRef, Vec<Change>> = HashMap::new();
    for meaning in &meanings {
        let (m, change) = meaning.change();
        changes.entry(m).or_default().push(change);
    }
    Ok(watches.iter().any(|(at, watch)| {
        changes
            .get(at)
            .is_some_and(|all| all.iter().any(|change| applies(watch, change)))
    }))
}

impl Effects<'_> {
    /// Whether a compute of `only` is due.
    #[must_use]
    pub fn due_any(&self, only: Only<'_>) -> bool {
        self.dues.any(only)
    }

    /// Runs the due recomputes of `only` in the middle of a write, until none of them is due, so
    /// what they store is what the ops so far leave. `only` must hold every group feeding one of
    /// its own and those that may change the currency of an amount they write ([`Plan::settling`]), or a
    /// value is settled on an input, or an amount fitted to a currency, that is not. Everything
    /// else waits for [`Effects::settle`]: the other groups, those these writes make due, every
    /// logic constraint, and every money re-fit, since a later op may still write an amount that
    /// fits. Pages, halving and limits are those of a settle.
    ///
    /// # Errors
    /// As [`Effects::settle`]; [`LogicFault::Marked`] between [`Effects::mark`] and its end, with
    /// nothing run.
    pub async fn settle_upstream(&mut self, only: Only<'_>) -> Result<(), LogicFault> {
        if self.dues.noted.is_some() {
            return Err(LogicFault::Marked);
        }
        self.settle_rounds(only, Refitting::Waiting).await
    }
}

// ── Rows a delete may not reach | docs/decisions.md 2.2 "Locked records" ──

/// The rows a delete leaves alone: it is refused when it would delete one or empty a reference of one
/// ([`Effects::deleting`]). The roots are judged by the caller, never here.
#[derive(Debug, Clone, Copy)]
pub struct Kept<'k> {
    /// By model, the condition on its root row ([`ROOT_ALIAS`]) that keeps a row. A row it is unknown
    /// for is not kept.
    pub conditions: &'k BTreeMap<ModelRef, Cond>,
    /// Rows no condition keeps: those the write itself created or wrote.
    pub own: &'k HashSet<(ModelRef, i64)>,
}

/// A model whose rows a delete reaches past its roots ([`delete_reaches`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reached {
    pub model: ModelRef,
    /// Whether two deletes may reach one row of it, the first emptying a reference the second then
    /// finds empty: the model is reached over several references, and one of them is emptied.
    pub twice: bool,
}

/// The models whose rows a delete of `root` rows deletes or empties a reference of, past the roots,
/// each once, in handle order; `root` itself when its own rows hang from it. Read from the plan alone,
/// in the size of what the delete reaches.
///
/// # Errors
/// More models reached than a walk can number, or a name that is no column.
pub fn delete_reaches(plan: &Plan, root: ModelRef) -> Result<Vec<Reached>, LogicFault> {
    let (edges, meanings) = reach_edges(plan, root)?;
    // By model, the references into it that the walk follows, and whether one is emptied.
    let mut found: BTreeMap<ModelRef, (usize, bool)> = BTreeMap::new();
    for edge in &edges {
        let Some(meaning) = usize::try_from(edge.tag).ok().and_then(|i| meanings.get(i)) else {
            continue;
        };
        let (count, emptied) = found.entry(meaning.model()).or_default();
        *count += 1;
        *emptied |= matches!(meaning, Meaning::Emptied(..));
    }
    Ok(found
        .into_iter()
        .map(|(model, (count, emptied))| Reached {
            model,
            twice: emptied && count > 1,
        })
        .collect())
}

impl Meaning {
    /// The model whose rows the tag holds.
    fn model(&self) -> ModelRef {
        match self {
            Self::Deleted(m) | Self::Emptied(m, _) => *m,
        }
    }
}

/// The tags of the models `kept` judges, past the roots (judged by the caller): the rows the walk's lock
/// takes beside its own, emptied references included, so a row judged free stays as it was judged until
/// the delete.
fn judged_tags(meanings: &[Meaning], kept: &Kept<'_>) -> Result<Vec<i64>, LogicFault> {
    meanings
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(_, m)| kept.conditions.contains_key(&m.model()))
        .map(|(i, _)| tag_number(i))
        .collect()
}

/// The rows of one walk page each condition of `kept` judges, by model: every tag of the model
/// together, each row once, without the walk's `roots` (rows of `meanings[0]`) and without `kept`'s own.
fn judged(
    roots: &[i64],
    meanings: &[Meaning],
    kept: &Kept<'_>,
    rows: &[(i64, i64)],
) -> BTreeMap<ModelRef, BTreeSet<i64>> {
    let mut out: BTreeMap<ModelRef, BTreeSet<i64>> = BTreeMap::new();
    if kept.conditions.is_empty() {
        return out;
    }
    let root = meanings.first().map(Meaning::model);
    // Read only when the roots' own model is judged.
    let roots: HashSet<i64> = match root {
        Some(root) if kept.conditions.contains_key(&root) => roots.iter().copied().collect(),
        _ => HashSet::new(),
    };
    for &(tag, id) in rows {
        let Some(model) = usize::try_from(tag)
            .ok()
            .and_then(|i| meanings.get(i))
            .map(Meaning::model)
        else {
            // A tag the walk never asked for is refused where the page is noted.
            continue;
        };
        if kept.conditions.contains_key(&model)
            && !(root == Some(model) && roots.contains(&id))
            && !kept.own.contains(&(model, id))
        {
            out.entry(model).or_default().insert(id);
        }
    }
    out
}

impl Effects<'_> {
    /// Judges one page of a delete's walk by `kept`: one statement for every model of it with a
    /// condition, its rows read by id; none when the page holds no row to judge.
    async fn judge(
        &self,
        reach: &Reach,
        meanings: &[Meaning],
        kept: &Kept<'_>,
        rows: &[(i64, i64)],
    ) -> Result<(), LogicFault> {
        let judged = judged(&reach.roots, meanings, kept, rows);
        let mut models = Vec::with_capacity(judged.len());
        let mut checks = Vec::with_capacity(judged.len());
        for (m, ids) in judged {
            let Some(keeps) = kept.conditions.get(&m) else {
                continue;
            };
            let model = model_of(self.registry, m)?;
            models.push(model);
            checks.push(FailingCheck {
                from: TableRef {
                    table: model.table.clone(),
                    alias: ident(ROOT_ALIAS)?,
                },
                rows: ids.into_iter().map(|id| (id, 0)).collect(),
                pass: Cond::Not(Box::new(keeps.clone())),
            });
        }
        if checks.is_empty() {
            return Ok(());
        }
        let found = self
            .tx
            .failing(&Failing {
                tenant: self.tx.tenant(),
                checks,
            })
            .await
            .map_err(LogicFault::db("judging what a delete reaches"))?;
        match found.first().and_then(|(k, _)| models.get(*k)) {
            Some(model) => Err(LogicFault::Kept {
                model: model.id.clone(),
            }),
            None => Ok(()),
        }
    }
}

// ── A total whose rows mix currencies, on the install | docs/decisions.md 7.20 part 5, #996 ──

impl<'a> Effects<'a> {
    /// The write is an install's: a stored total whose rows mix currencies (`ZN-H871`) keeps its
    /// value when the tenant `had` it before ([`Effects::kept_totals`], which starts from `kept`,
    /// what the writes before this one left); a new one is left to its recompute pass. One of a
    /// record this write created ends the settle ([`Effects::stopped_at`]).
    pub fn keep_mixed(&mut self, had: &'a mixed::Had, kept: mixed::Kept) {
        self.mixed = Some(mixed::Install {
            had,
            created: BTreeSet::new(),
            kept,
            stopped: None,
        });
    }

    /// The totals this write left as stored so far, taken.
    pub fn kept_totals(&mut self) -> mixed::Kept {
        self.mixed
            .as_mut()
            .map_or_default(|m| std::mem::take(&mut m.kept))
    }

    /// The record (its model's id and its own) whose mixed total ended the settle, if one did.
    #[must_use]
    pub fn stopped_at(&self) -> Option<(&str, i64)> {
        let (model, id) = self.mixed.as_ref()?.stopped.as_ref()?;
        Some((model, *id))
    }

    /// [`Effects::recompute`] of a page of `live` rows of group `at`. A page refused for a total
    /// whose rows mix currencies is [`PageFault::Waits`] while another group of its loop may still
    /// bring them together; after that, on an install, those records keep what is stored and the
    /// others are computed together, in the same transaction. The refused try wrote nothing: the
    /// check runs before the page's `UPDATE`.
    async fn recompute_kept(
        &mut self,
        model: &Model,
        at: usize,
        live: &[i64],
        only: Only<'_>,
        refitting: Refitting,
    ) -> Result<(Vec<i64>, Vec<Refit>), PageFault> {
        let Some(group) = self.plan.computes(model.handle()).get(at) else {
            return Ok((Vec::new(), Vec::new()));
        };
        let mut mixes = Vec::new();
        let fault = match self
            .recompute(model, (at, group), live, refitting, &mut mixes)
            .await
        {
            Ok(done) => {
                if let Some(install) = &mut self.mixed {
                    install.kept.computed(model, group, live);
                }
                return Ok(done);
            }
            Err(fault) => fault,
        };
        let refused = matches!(&fault, PageFault::Unwritten(LogicFault::Logic { error, .. })
            if mixed::refused(model, group, error));
        if !refused {
            return Err(fault);
        }
        if self.may_agree_later(only, (model.handle(), at)) {
            return Err(PageFault::Waits(fault.into_fault()));
        }
        let Some(install) = &mut self.mixed else {
            return Err(fault);
        };
        if !install.keeps(model, group, &mixes) {
            return Err(fault);
        }
        let rest = mixed::without(live, &mixes);
        let done = self
            .recompute(model, (at, group), &rest, refitting, &mut mixes)
            .await?;
        if let Some(install) = &mut self.mixed {
            install.kept.computed(model, group, &rest);
        }
        Ok(done)
    }

    /// Whether another group of the rank of `key` is still to run: later in this run, or due again
    /// by what this run wrote. Such a group may be in a loop with the total `key` names and write
    /// the currency of its rows. Totals put back since the last write do not count, so a run that
    /// writes nothing ends the wait and the total is judged on what is stored.
    fn may_agree_later(&self, only: Only<'_>, key: (ModelRef, usize)) -> bool {
        let rank = self.plan.rank(key.0, key.1);
        let counts = |k: &(ModelRef, usize)| {
            *k != key
                && only.holds(k)
                && !self.waiting.contains(k)
                && self.plan.rank(k.0, k.1) == rank
        };
        !self.round.is_empty() || self.dues.computes.keys().any(counts)
    }
}

impl mixed::Install<'_> {
    /// Whether a page refused by a formula's mix check leaves the records `mixes`, found in its
    /// batch, as they are stored: some were found, and this write created none of them (the first
    /// one it did ends the settle: it has nothing to keep). A total the tenant had is counted as
    /// kept. A new one is not judged here: its recompute pass runs after this step, when the
    /// currencies its rows compute are those of the release too, and holds the tenant if they still
    /// mix.
    fn keeps(&mut self, model: &Model, group: &Group, mixes: &[i64]) -> bool {
        if mixes.is_empty() {
            return false;
        }
        let created = |id: &&i64| self.created.contains(&(model.handle(), **id));
        if let Some(&id) = mixes.iter().find(created) {
            self.stopped = Some((model.id.clone(), id));
            return false;
        }
        if self.had.holds(model, group) {
            self.kept.add(model, group, mixes);
        }
        true
    }
}

// ── Rows that name an owner, held before they are noted | docs/decisions.md 2.2, #997 ──

/// The tags of a delete's walk whose rows name an owner the delete did not reach them by: a watch the
/// delete sets off steps last through a `children` field, so the row's own reference names the owner, and
/// that reference is not the one edge leading to the tag. Another transaction can move such a row to a new
/// owner while the delete goes on, and the new owner has counted it. The others need no lock for their
/// notes: a row that leaves the reference it was reached by leaves the delete too, and an owner that
/// reaches the row by a reference of its own is not changed by what the row holds.
fn owner_tags(
    registry: &Registry,
    plan: &Plan,
    edges: &[ReachEdge],
    meanings: &[Meaning],
) -> Vec<i64> {
    // The column each tag is reached by; none when several edges lead to it: a row may leave one of
    // them and still be reached by another.
    let mut reached_by: BTreeMap<i64, Option<&Ident>> = BTreeMap::new();
    for e in edges {
        reached_by
            .entry(e.tag)
            .and_modify(|column| *column = None)
            .or_insert(Some(&e.column));
    }
    reached_by
        .into_iter()
        .filter(|(tag, by)| {
            usize::try_from(*tag)
                .ok()
                .and_then(|i| meanings.get(i))
                .is_some_and(|meaning| {
                    let (model, change) = meaning.change();
                    plan.watches(model)
                        .iter()
                        .filter(|w| applies(w, &change))
                        .filter_map(|w| owner_column(registry, w))
                        .any(|column| *by != Some(column))
                })
        })
        .map(|(tag, _)| tag)
        .collect()
}

/// The column of the rows `watch` watches that names the record they hang from, when its last step is a
/// `children` field ([`last_inverse`]).
fn owner_column<'r>(registry: &'r Registry, watch: &Watch) -> Option<&'r Ident> {
    let inverse = last_inverse(registry, watch)?;
    registry
        .get(watch.hops.last()?.to)?
        .field(inverse)?
        .column()
}

impl Effects<'_> {
    /// Locks the rows of one page of a delete's walk under `tags` that the walk's own lock did not take
    /// (past the lock cap), `FOR UPDATE` in id order within the page: one statement per model of the page
    /// with such rows, none when the lock took them all. The pages come in the walk's order, so two
    /// writes that share rows of several pages can deadlock (`409 ZN-H454`, nothing written). Its round
    /// trip is its own: the statements after it must read what the lock left, each row as it then stays
    /// until the delete.
    async fn hold_page(
        &self,
        cursor: &ReachCursor,
        meanings: &[Meaning],
        tags: &[i64],
        rows: &[(i64, i64)],
    ) -> Result<(), LogicFault> {
        for (m, ids) in left_by_lock(meanings, tags, |tag| cursor.holds(tag), rows) {
            let model = model_of(self.registry, m)?;
            let id = ident("id")?;
            self.tx
                .select_for_update(
                    &Select {
                        tenant: self.tx.tenant(),
                        from: TableRef {
                            table: model.table.clone(),
                            alias: ident(ROOT_ALIAS)?,
                        },
                        columns: vec![col(&id)?],
                        filter: Cond::In {
                            col: col(&id)?,
                            values: ints(&ids),
                            negated: false,
                        },
                        order: vec![zn_sql::query::OrderBy {
                            col: col(&id)?,
                            dir: zn_sql::query::Dir::Asc,
                            nulls_first: false,
                        }],
                        limit: None,
                        offset: None,
                    },
                    RowLock::Update,
                )
                .await
                .map_err(LogicFault::db("locking what a delete reaches"))?;
        }
        Ok(())
    }
}

/// The rows of one walk page under `tags` whose tag the walk's lock does not hold, by model, each once.
fn left_by_lock(
    meanings: &[Meaning],
    tags: &[i64],
    holds: impl Fn(i64) -> bool,
    rows: &[(i64, i64)],
) -> BTreeMap<ModelRef, BTreeSet<i64>> {
    let left: BTreeMap<i64, ModelRef> = tags
        .iter()
        .filter(|tag| !holds(**tag))
        .filter_map(|tag| {
            let meaning = meanings.get(usize::try_from(*tag).ok()?)?;
            Some((*tag, meaning.model()))
        })
        .collect();
    let mut out: BTreeMap<ModelRef, BTreeSet<i64>> = BTreeMap::new();
    if left.is_empty() {
        return out;
    }
    for (tag, id) in rows {
        if let Some(model) = left.get(tag) {
            out.entry(*model).or_default().insert(*id);
        }
    }
    out
}

// ── A computed reference that moves its row to another owner | docs/decisions.md 2.2, #999 ──

impl Effects<'_> {
    /// Makes due the owners that rows of `model` leave when group `at` writes `rows` (new values in
    /// `columns` order) over the stored values `current`: called before the write, since a walk back from
    /// the rows after it finds only the owner they moved to. The row's stored reference, just read, names
    /// the record it leaves, so the walk starts there: no statement when that record is the owner, one per
    /// step above it otherwise, and none at all for a group that computes no such reference or a page in
    /// which no row leaves one ([`Plan::reparents`]).
    async fn note_leaving(
        &mut self,
        model: &Model,
        at: usize,
        columns: &[Ident],
        rows: &[(i64, Vec<Option<Value>>)],
        current: &HashMap<i64, Vec<Option<Value>>>,
    ) -> Result<(), LogicFault> {
        let plan = self.plan;
        let m = model.handle();
        for &k in plan.reparents(m, at) {
            let Some(watch) = plan.watches(m).get(k) else {
                continue;
            };
            let (Some((_, above)), Some(column)) =
                (watch.hops.split_last(), owner_column(self.registry, watch))
            else {
                continue;
            };
            let owners = self
                .walk(above, left_by(columns, column, rows, current), false)
                .await?;
            if !owners.is_empty() {
                self.dues.add(watch.target, watch.owner, owners);
            }
        }
        Ok(())
    }
}

/// The records the reference `column` of `rows` names in the stored values `current` and no longer does
/// in the new ones, both in `columns` order.
fn left_by(
    columns: &[Ident],
    column: &Ident,
    rows: &[(i64, Vec<Option<Value>>)],
    current: &HashMap<i64, Vec<Option<Value>>>,
) -> BTreeSet<i64> {
    let Some(i) = columns.iter().position(|c| c == column) else {
        return BTreeSet::new();
    };
    rows.iter()
        .filter_map(|(id, next)| {
            let Some(Some(Value::Int(left))) = current.get(id).and_then(|now| now.get(i)) else {
                return None;
            };
            let stays = matches!(next.get(i), Some(Some(Value::Int(to))) if to == left);
            (!stays).then_some(*left)
        })
        .collect()
}

// ── Values read through references | docs/decisions.md 2.2 "Values read through references", #998 ──

/// The lock of rows before a write of them: `FOR UPDATE` when it writes a field that is read through a
/// reference ([`Plan::read_through`]), so that it waits for every row another transaction has open that
/// names one of them, else what its `UPDATE` takes.
#[must_use]
pub fn written_lock(read_through: bool) -> RowLock {
    if read_through {
        RowLock::Update
    } else {
        RowLock::NoKeyUpdate
    }
}

/// The tags of a delete's walk whose rows lose a reference that is read through a reference to them: a
/// line reads the rate of its product's category, and the category goes. Emptying it is a write like any
/// other, so those rows are taken alone before the walk back looks for what names them.
fn emptied_tags(plan: &Plan, meanings: &[Meaning]) -> Result<Vec<i64>, LogicFault> {
    meanings
        .iter()
        .enumerate()
        .filter(|(_, meaning)| match meaning {
            Meaning::Emptied(m, field) => plan.read_through(*m, std::iter::once(field.as_str())),
            Meaning::Deleted(_) => false,
        })
        .map(|(i, _)| tag_number(i))
        .collect()
}

impl Effects<'_> {
    /// One step back over rows this write does not hold, the middle rows of a path: they are locked
    /// before the step is read, a pool's lock cap of them at a time, in id order.
    ///
    /// Over a `ref` or a link they are taken `FOR UPDATE` by a statement of its own, sent with the read:
    /// a row naming one that another transaction has open is waited for, and the read's snapshot, taken
    /// after the lock, holds it. Over a `children` field the row itself names the next one, so the read
    /// locks it as an `UPDATE` would and answers the reference it then has: another transaction that is
    /// moving it is waited for. One round trip either way; over a reference one statement more.
    async fn back_over(&self, hop: &Hop, ids: &BTreeSet<i64>) -> Result<BTreeSet<i64>, LogicFault> {
        let stepped = model_of(self.registry, hop.to)?;
        let by_name = model_of(self.registry, hop.from)?
            .field(&hop.field)
            .is_some_and(|f| names_rows(&f.kind));
        let id = ident("id")?;
        let in_id_order = vec![zn_sql::query::OrderBy {
            col: col(&id)?,
            dir: zn_sql::query::Dir::Asc,
            nulls_first: false,
        }];
        let cap = usize::try_from(self.tx.lock_cap()).unwrap_or(usize::MAX);
        let ids: Vec<i64> = ids.iter().copied().collect();
        let mut found = BTreeSet::new();
        for chunk in ids.chunks(cap.max(1)) {
            let chunk: BTreeSet<i64> = chunk.iter().copied().collect();
            let mut read = self.back(hop, &chunk)?;
            let rows = if by_name {
                let lock = Select {
                    tenant: self.tx.tenant(),
                    from: TableRef {
                        table: stepped.table.clone(),
                        alias: ident(ROOT_ALIAS)?,
                    },
                    columns: vec![col(&id)?],
                    filter: Cond::In {
                        col: col(&id)?,
                        values: ints(&chunk),
                        negated: false,
                    },
                    order: in_id_order.clone(),
                    limit: None,
                    offset: None,
                };
                let locks = [(lock, RowLock::Update)];
                if crate::zz("step-over-unlocked") {
                    self.tx.select(&read).await
                } else {
                    self.tx.lock_then_select(&locks, &read).await
                }
            } else {
                read.order.clone_from(&in_id_order);
                if crate::zz("step-children-unlocked") {
                    self.tx.select(&read).await
                } else {
                    self.tx.select_for_update(&read, RowLock::NoKeyUpdate).await
                }
            };
            found.extend(self.found_back(hop, rows)?);
        }
        Ok(found)
    }

    /// The rows a step back over `hop` answered, as ids.
    fn found_back(
        &self,
        hop: &Hop,
        rows: Result<Vec<zn_sql::Row>, zn_sql::DbError>,
    ) -> Result<BTreeSet<i64>, LogicFault> {
        let from = model_of(self.registry, hop.from)?;
        let rows = rows.map_err(LogicFault::db(format!(
            "walking back {}.{}",
            from.id, hop.field
        )))?;
        Ok(first_ids(&rows))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_taken_back_leave_what_was_due_before() {
        let before: BTreeMap<u8, BTreeSet<i64>> =
            BTreeMap::from([(1, BTreeSet::from([10, 11])), (2, BTreeSet::from([20]))]);
        let mut due = before.clone();
        // Recorded: only the rows not due yet come back.
        let fresh = due_add(
            due.entry(1).or_default(),
            BTreeSet::from([11, 12, 13]),
            true,
        );
        assert_eq!(fresh, [12, 13]);
        let new_key = due_add(due.entry(3).or_default(), BTreeSet::from([30]), true);
        assert_eq!(new_key, [30]);
        for id in fresh {
            forget(&mut due, &1, id);
        }
        for id in new_key {
            forget(&mut due, &3, id);
        }
        assert_eq!(
            due, before,
            "11 was due before and stays; key 3 goes with its last row"
        );
        // Not recorded: everything is added, nothing comes back.
        assert_eq!(
            due_add(due.entry(2).or_default(), BTreeSet::from([21]), false),
            Vec::<i64>::new()
        );
        assert_eq!(due.get(&2), Some(&BTreeSet::from([20, 21])));
        // A row or key not due is left alone.
        forget(&mut due, &9, 1);
        forget(&mut due, &2, 99);
        assert_eq!(due.get(&2), Some(&BTreeSet::from([20, 21])));
    }

    fn dues_before_a_mark() -> Dues<u8> {
        let mut dues = Dues::default();
        dues.add(Target::Compute(0), 1, BTreeSet::from([10, 11]));
        dues.add(Target::Constraint(2), 2, BTreeSet::from([20]));
        dues
    }

    fn notes_after_a_mark(dues: &mut Dues<u8>) {
        dues.mark();
        dues.add(Target::Compute(0), 1, BTreeSet::from([11, 12]));
        dues.add(Target::Compute(1), 3, BTreeSet::from([30]));
        dues.add(Target::Constraint(2), 2, BTreeSet::from([21]));
    }

    #[test]
    fn undo_gives_back_exactly_the_work_the_notes_since_the_mark_made_due() {
        let before = dues_before_a_mark();
        let mut dues = dues_before_a_mark();
        notes_after_a_mark(&mut dues);
        assert_ne!(dues.computes, before.computes, "the notes made work due");
        dues.undo();
        assert_eq!(dues.computes, before.computes);
        assert_eq!(dues.constraints, before.constraints);
        assert!(dues.noted.is_none(), "undo stops recording");
        // Without a mark it changes nothing.
        dues.undo();
        assert_eq!(dues.computes, before.computes);
    }

    #[test]
    fn keep_leaves_the_work_the_notes_since_the_mark_made_due() {
        let mut dues = dues_before_a_mark();
        notes_after_a_mark(&mut dues);
        dues.keep();
        assert!(dues.noted.is_none(), "keep stops recording");
        assert_eq!(
            dues.computes,
            BTreeMap::from([
                ((1, 0), BTreeSet::from([10, 11, 12])),
                ((3, 1), BTreeSet::from([30])),
            ])
        );
        assert_eq!(
            dues.constraints,
            BTreeMap::from([((2, 2), BTreeSet::from([20, 21]))])
        );
        // After keep, a later undo has nothing to take back.
        dues.undo();
        assert_eq!(dues.computes.len(), 2);
    }

    /// Between a mark and its end a settle of some groups is refused and takes nothing; after it,
    /// it takes those groups and leaves the others and the constraints due. No model here has a
    /// compute, so the settle itself sends nothing.
    #[tokio::test]
    async fn a_settle_of_some_groups_is_refused_inside_a_mark()
    -> Result<(), Box<dyn std::error::Error>> {
        let t = zn_testkit::TestDb::new("logic_marked_settle", "SELECT 1;").await?;
        let reg = walk_registry();
        let plan = Plan::new(&reg);
        let runtime = Arc::new(Runtime::empty());
        let (line, part) = (walk_model(&reg, "line"), walk_model(&reg, "part"));
        let tx = t.db().begin(zn_sql::query::TenantId(1)).await?;
        let mut effects = Effects::new(&tx, &reg, &plan, &runtime, json!({}));
        for (target, m) in [
            (Target::Compute(0), line),
            (Target::Compute(0), part),
            (Target::Constraint(0), line),
        ] {
            effects.dues.add(target, m, BTreeSet::from([1]));
        }
        let lines = BTreeSet::from([(line, 0)]);
        effects.mark();
        for only in [Only::Every, Only::Groups(&lines)] {
            assert_eq!(effects.settle_upstream(only).await, Err(LogicFault::Marked));
        }
        assert!(effects.due_any(Only::Groups(&lines)), "nothing taken");
        effects.keep();
        effects.settle_upstream(Only::Groups(&lines)).await?;
        assert!(!effects.due_any(Only::Groups(&lines)));
        assert_eq!(
            effects.dues.computes,
            BTreeMap::from([((part, 0), BTreeSet::from([1]))])
        );
        assert_eq!(effects.dues.constraints.len(), 1, "constraints wait");
        effects.settle_upstream(Only::Every).await?;
        assert!(!effects.due_any(Only::Every));
        tx.commit().await?;
        Ok(())
    }

    /// Two long chains one after the other are no loop: only the runs of one rank in a row count.
    #[test]
    fn a_settle_counts_the_runs_of_one_rank_in_a_row() {
        let mut runs = Runs::default();
        for rank in [0, 1, 4] {
            for run in 1..=MAX_ROUNDS {
                assert!(runs.allow(rank), "run {run} of rank {rank}");
            }
        }
        assert!(!runs.allow(4), "one more is a loop that does not settle");
        assert!(runs.allow(5));
    }

    #[test]
    fn a_settle_takes_the_lowest_rank_of_its_groups_and_leaves_the_rest() {
        let mut dues = dues_before_a_mark();
        dues.add(Target::Compute(1), 3, BTreeSet::from([30]));
        dues.add(Target::Compute(0), 4, BTreeSet::from([40]));
        // Model 1 ranks last; the groups of 3 and 4 share a rank.
        let rank = |(m, _)| usize::from(m == 1);
        let named = BTreeSet::from([(1, 0), (4, 1)]);
        let absent = BTreeSet::from([(1, 1), (4, 1)]);
        assert!(dues.any(Only::Every) && dues.any(Only::Groups(&named)));
        assert!(!dues.any(Only::Groups(&absent)));
        assert_eq!(dues.take_lowest(Only::Groups(&absent), rank), None);
        let shared = BTreeMap::from([
            ((3, 1), BTreeSet::from([30])),
            ((4, 0), BTreeSet::from([40])),
        ]);
        assert_eq!(dues.take_lowest(Only::Every, rank), Some((0, shared)));
        // Only the named groups count, whatever ranks lower; the constraints stay due.
        dues.add(Target::Compute(1), 3, BTreeSet::from([31]));
        let last = BTreeMap::from([((1, 0), BTreeSet::from([10, 11]))]);
        assert_eq!(
            dues.take_lowest(Only::Groups(&named), rank),
            Some((1, last))
        );
        assert!(!dues.any(Only::Groups(&named)), "taken");
        assert_eq!(
            dues.computes,
            BTreeMap::from([((3, 1), BTreeSet::from([31]))])
        );
        assert_eq!(
            dues.constraints,
            BTreeMap::from([((2, 2), BTreeSet::from([20]))])
        );
        assert!(dues.take_lowest(Only::Every, rank).is_some());
        assert!(!dues.any(Only::Every), "constraints are no computes");
        assert_eq!(dues.take_lowest(Only::Every, rank), None);
    }

    // ── What a delete reaches ──

    /// A `ref` of the module `walk` to `target`, with its `on_delete`.
    fn to(name: &str, target: &str, on_delete: &str) -> Json {
        json!({"name": name, "label": name, "help": "A reference",
               "type": {"kind": "ref", "target": format!("walk:{target}"), "on_delete": on_delete}})
    }

    /// The module `walk`: `head` rows own `line` rows; a `part` hangs from both and from a parent
    /// part (a diamond and a reference to its own model); a `mark` loses its line when the line
    /// goes; a `hold` refuses the delete of its head; a `tag` links to heads (`ref_many`); `other`
    /// is unrelated.
    fn walk_registry() -> Registry {
        walk_with(vec![])
    }

    /// [`walk_registry`] with the fields `more` on `mark`.
    fn walk_with(more: Vec<Json>) -> Registry {
        let on_mark: Vec<(&str, Json)> = more.into_iter().map(|f| ("mark", f)).collect();
        walk_plus(&on_mark)
    }

    /// [`walk_registry`] with the fields `more`, each on the model it names.
    fn walk_plus(more: &[(&str, Json)]) -> Registry {
        let model = |i: usize, name: &str, mut fields: Vec<Json>| {
            fields.extend(
                more.iter()
                    .filter(|(m, _)| *m == name)
                    .map(|(_, f)| f.clone()),
            );
            let mut all = vec![json!({"name": "title", "label": "Title", "help": "A title",
                                      "type": {"kind": "text"}, "pii": false})];
            all.extend(fields);
            for (k, f) in all.iter_mut().enumerate() {
                f["stable_id"] = json!(k + 1);
            }
            json!({"id": format!("walk:{name}"), "stable_id": i, "label": name,
                   "help": "A model of the walk", "fields": all})
        };
        let module = json!({"format": 1,
        "module": {"name": "walk", "version": "0.1.0", "framework": "^0.1", "label": "Walk",
                   "summary": "Shapes of a delete's walk"},
        "models": [
            model(1, "head", vec![]),
            model(2, "line", vec![to("head", "head", "cascade")]),
            model(3, "part", vec![to("head", "head", "cascade"), to("line", "line", "cascade"),
                                  to("parent", "part", "cascade")]),
            model(4, "mark", vec![to("line", "line", "set_null")]),
            model(5, "hold", vec![to("head", "head", "restrict")]),
            model(6, "tag", vec![json!({"name": "heads", "label": "Heads", "help": "Links",
                                        "type": {"kind": "ref_many", "target": "walk:head"}}),
                                 json!({"name": "parts", "label": "Parts", "help": "Links",
                                        "type": {"kind": "ref_many", "target": "walk:part"}})]),
            model(7, "other", vec![]),
        ]});
        let manifest: zn_engine::manifest::Manifest =
            serde_json::from_value(module).unwrap_or_else(|e| panic!("{e}"));
        Registry::load(&[manifest], &zn_engine::physical::Catalog::default())
            .unwrap_or_else(|e| panic!("{e:#?}"))
    }

    fn walk_model(reg: &Registry, name: &str) -> ModelRef {
        reg.model(&format!("walk:{name}"))
            .map_or_else(|| panic!("no {name}"), Model::handle)
    }

    /// Each edge as (from, model, field, to), the tags read through `meanings`.
    fn described(reg: &Registry, edges: &[ReachEdge], meanings: &[Meaning]) -> BTreeSet<String> {
        let id_of = |m: ModelRef| reg.get(m).map_or("?", |m| m.id.as_str());
        let say = |tag: i64| match usize::try_from(tag).ok().and_then(|i| meanings.get(i)) {
            Some(Meaning::Deleted(m)) => format!("deleted {}", id_of(*m)),
            Some(Meaning::Emptied(m, f)) => format!("emptied {}.{f}", id_of(*m)),
            None => panic!("tag {tag} means nothing"),
        };
        edges
            .iter()
            .map(|e| {
                let m = reg
                    .models()
                    .iter()
                    .find(|m| m.table == e.table)
                    .unwrap_or_else(|| panic!("no model has table {}", e.table));
                let f = m
                    .fields()
                    .iter()
                    .find(|f| f.column() == Some(&e.column))
                    .unwrap_or_else(|| panic!("no field has column {}", e.column));
                assert_eq!(e.pick.as_str(), "id");
                format!("{} -> {}.{} -> {}", say(e.from), m.id, f.name, say(e.tag))
            })
            .collect()
    }

    #[test]
    fn a_delete_walks_every_cascade_down_and_every_set_null_one_level() -> Result<(), LogicFault> {
        let reg = walk_registry();
        let (edges, meanings) = reach_edges(&Plan::new(&reg), walk_model(&reg, "head"))?;
        assert_eq!(
            meanings.first(),
            Some(&Meaning::Deleted(walk_model(&reg, "head")))
        );
        assert_eq!(
            described(&reg, &edges, &meanings),
            BTreeSet::from(
                [
                    "deleted walk:head -> walk:line.head -> deleted walk:line",
                    "deleted walk:head -> walk:part.head -> deleted walk:part",
                    "deleted walk:line -> walk:part.line -> deleted walk:part",
                    "deleted walk:part -> walk:part.parent -> deleted walk:part",
                    "deleted walk:line -> walk:mark.line -> emptied walk:mark.line",
                ]
                .map(String::from)
            ),
            "restrict, links and unrelated models are not walked"
        );
        // Each model reached has one tag, however many paths reach it.
        let deleted = meanings
            .iter()
            .filter(|m| matches!(m, Meaning::Deleted(_)))
            .count();
        assert_eq!(deleted, 3);
        assert_eq!(edges.len(), 5);
        Ok(())
    }

    #[test]
    fn a_delete_of_a_model_nothing_points_at_has_no_edges() -> Result<(), LogicFault> {
        let reg = walk_registry();
        for name in ["other", "mark", "hold"] {
            let (edges, meanings) = reach_edges(&Plan::new(&reg), walk_model(&reg, name))?;
            assert!(edges.is_empty(), "{name}");
            assert_eq!(meanings, vec![Meaning::Deleted(walk_model(&reg, name))]);
        }
        Ok(())
    }

    /// Which deletes set off a watch: of the rows a path passes through (not of the owner itself),
    /// of rows the database deletes with the roots, or that empty a reference the watch reads.
    #[test]
    fn a_delete_sets_off_the_watches_on_what_it_deletes_or_empties() -> Result<(), LogicFault> {
        let reg = walk_registry();
        let plan = Plan::new(&reg);
        let at = |name: &str| walk_model(&reg, name);
        let hop = |from: &str, field: &str, to: &str| Hop {
            from: at(from),
            field: field.to_owned(),
            to: at(to),
        };
        let watch = |owner: &str, hops: Vec<Hop>, trigger: &str| Watch {
            owner: at(owner),
            target: Target::Compute(0),
            hops,
            triggers: BTreeSet::from([trigger.to_owned()]),
            named: false,
        };
        // The owner's own title: gone with the owner, so no delete makes it due.
        let own = watch("line", vec![], "title");
        // A mark's line, on the mark itself: emptied when the line goes.
        let emptied = watch("mark", vec![], "line");
        // A part's parent's title, on the parts.
        let parent = watch("part", vec![hop("part", "parent", "part")], "title");
        let sets_off = |root: &str, on: &str, w: &Watch| {
            delete_sets_off(&plan, at(root), &[(at("other"), &own), (at(on), w)])
        };
        for root in ["head", "line", "mark", "part", "other"] {
            assert!(!sets_off(root, "line", &own)?, "{root}: own fields");
            // Reached from the head through its lines.
            let expected = matches!(root, "head" | "line");
            assert_eq!(sets_off(root, "mark", &emptied)?, expected, "{root}");
            // By its own rows, or cascading from its head or line.
            let expected = matches!(root, "head" | "line" | "part");
            assert_eq!(sets_off(root, "part", &parent)?, expected, "{root}");
        }
        // Another field than the one emptied is not set off.
        let title = watch("mark", vec![], "title");
        assert!(!sets_off("line", "mark", &title)?);
        assert!(!delete_sets_off(&plan, at("head"), &[])?, "nothing watched");
        Ok(())
    }

    #[test]
    fn a_walk_locks_the_deleted_models_a_link_targets_past_the_roots() -> Result<(), LogicFault> {
        let reg = walk_registry();
        let plan = Plan::new(&reg);
        // Links target heads and parts: a head's delete locks the parts it reaches (the head, the
        // root, is locked anyway), a line's too; nothing else is linked.
        for (root, linked) in [
            ("head", vec!["part"]),
            ("line", vec!["part"]),
            ("mark", vec![]),
        ] {
            let (_, meanings) = reach_edges(&plan, walk_model(&reg, root))?;
            let tags = linked_tags(&plan, &meanings)?;
            let names: Vec<&str> = tags
                .iter()
                .map(
                    |t| match usize::try_from(*t).ok().and_then(|i| meanings.get(i)) {
                        Some(Meaning::Deleted(m)) => reg.get(*m).map_or("?", |m| m.id.as_str()),
                        _ => "?",
                    },
                )
                .map(|id| id.trim_start_matches("walk:"))
                .collect();
            assert_eq!(names, linked, "{root}");
        }
        for (model, linked) in [
            ("head", true),
            ("part", true),
            ("line", false),
            ("tag", false),
        ] {
            assert_eq!(plan.linked(walk_model(&reg, model)), linked, "{model}");
        }
        Ok(())
    }

    #[test]
    fn a_delete_lower_down_walks_only_what_hangs_below() -> Result<(), LogicFault> {
        let reg = walk_registry();
        let (edges, meanings) = reach_edges(&Plan::new(&reg), walk_model(&reg, "line"))?;
        assert_eq!(
            described(&reg, &edges, &meanings),
            BTreeSet::from(
                [
                    "deleted walk:line -> walk:part.line -> deleted walk:part",
                    "deleted walk:line -> walk:mark.line -> emptied walk:mark.line",
                    "deleted walk:part -> walk:part.parent -> deleted walk:part",
                ]
                .map(String::from)
            )
        );
        Ok(())
    }

    // ── Records being deleted ──

    #[test]
    fn a_recompute_checks_the_reference_columns_it_changes_against_their_target() {
        let reg = walk_registry();
        let part = reg.model("walk:part").unwrap_or_else(|| panic!("no part"));
        let head = reg.model("walk:head").unwrap_or_else(|| panic!("no head"));
        let line = reg.model("walk:line").unwrap_or_else(|| panic!("no line"));
        let cols = ["title", "head", "line"].map(|c| ident(c).unwrap_or_else(|e| panic!("{e}")));
        let int = |i: i64| Some(Value::Int(i));
        let rows = vec![(1, vec![Some(Value::Text("t".into())), int(10), int(20)])];
        let checks = |current: &HashMap<i64, Vec<Option<Value>>>| {
            ref_checks(&reg, part, &cols, &rows, current).unwrap_or_else(|e| panic!("{e}"))
        };
        let probe = |table: &Ident, id: i64| {
            zn_sql::cascade::free_targets(table, &[id]).unwrap_or_else(|e| panic!("{e}"))
        };
        let named = |model: &Model, id: i64| Checked {
            target: model.id.clone(),
            table: model.table.clone(),
            ids: vec![id],
        };
        // Both references new: both probed, each named with its targets.
        assert_eq!(
            checks(&HashMap::new()),
            (
                Cond::And(vec![probe(&head.table, 10), probe(&line.table, 20)]),
                vec![named(head, 10), named(line, 20)]
            )
        );
        // The head unchanged: only the line is probed, and named.
        let kept = HashMap::from([(1, vec![None, int(10), None])]);
        assert_eq!(
            checks(&kept),
            (
                Cond::And(vec![probe(&line.table, 20)]),
                vec![named(line, 20)]
            )
        );
        // Nothing changed: nothing to check. A text column is never a reference.
        let same = HashMap::from([(1, vec![None, int(10), int(20)])]);
        assert_eq!(checks(&same), (Cond::True, vec![]));
    }

    #[test]
    fn only_a_reference_a_recompute_changes_is_checked() {
        let int = |i: i64| Some(Value::Int(i));
        let rows = vec![
            (1, vec![int(10), Some(Value::Text("x".into()))]),
            (2, vec![int(20), None]),
            (3, vec![int(30), None]),
            (4, vec![None, None]),
            (5, vec![int(10), None]),
        ];
        let current = HashMap::from([
            (1, vec![int(11), None]),
            (2, vec![int(20), None]),
            (3, vec![None, None]),
            (4, vec![int(40), None]),
        ]);
        // 1 moved, 2 unchanged, 3 newly set, 4 cleared, 5 not read before; 10 counted once.
        assert_eq!(new_targets(&rows, &current, 0), [10, 30]);
        // A column holding no ids, and one past the row, give none.
        assert_eq!(new_targets(&rows, &current, 1), Vec::<i64>::new());
        assert_eq!(new_targets(&rows, &current, 2), Vec::<i64>::new());
    }

    /// The pages of a group: `size` ids at a time in order, the last one shorter, and smaller for
    /// the rest of the group once one is halved.
    #[test]
    fn a_group_runs_in_pages_and_halves_down_to_one_row() {
        let ids: Vec<i64> = (1..=25).collect();
        let mut pages = Pager::new(&ids, 10);
        let mut ran = Vec::new();
        while let Some(page) = pages.next() {
            ran.push(page.to_vec());
            pages.done();
        }
        assert_eq!(
            ran.iter().map(Vec::len).collect::<Vec<_>>(),
            vec![10, 10, 5]
        );
        assert_eq!(ran.concat(), ids);
        // A page of 10 halves to 5, then to 2, then to 1, and a page of one live row cannot.
        let mut pages = Pager::new(&ids, 10);
        assert!(pages.halve(10));
        assert_eq!(pages.next().map(<[i64]>::len), Some(5));
        assert!(pages.halve(5));
        assert_eq!(pages.next(), Some(&ids[..2]));
        assert!(pages.halve(2));
        assert_eq!(pages.next(), Some(&ids[..1]));
        assert!(!pages.halve(1));
        assert!(!pages.halve(0));
        pages.done();
        // The rest of the group stays at the halved size.
        assert_eq!(pages.next(), Some(&ids[1..2]));
        // A page whose ids are mostly gone halves on what it held, not what lived.
        let mut pages = Pager::new(&ids, 10);
        pages.done();
        pages.done();
        assert_eq!(pages.next().map(<[i64]>::len), Some(5));
        assert!(pages.halve(3));
        assert_eq!(pages.next(), Some(&ids[20..22]));
        // Nothing due, and a size of 0 read as 1.
        assert_eq!(Pager::new(&[], 10).next(), None);
        assert_eq!(Pager::new(&ids, 0).next(), Some(&ids[..1]));
    }

    /// Faults of size halve; the deadline only while the request's or job's own is ahead; nothing
    /// else halves, and no fault after a page's write (else the rows it wrote would read unchanged
    /// on the retry and what depends on them would never be due).
    #[test]
    fn which_faults_halve() {
        let logic = |code| LogicFault::Logic {
            module: "m".into(),
            function: "f".into(),
            error: LogicError::new(code, "x"),
        };
        let budget = || LogicFault::Budget {
            model: "m".into(),
            limit: 1,
            read: 2,
        };
        let memory = || LogicFault::Db {
            step: "s".into(),
            error: zn_sql::DbError::AnswerMemory {
                tenant_share: false,
                waited_ms: 0,
            },
        };
        for room in [true, false] {
            for size in [
                budget(),
                memory(),
                logic(LogicCode::InputBudget),
                logic(LogicCode::Memory),
            ] {
                let shown = size.to_string();
                assert!(halves(&PageFault::Unwritten(size), room), "{shown}");
            }
            for deadline in [LogicCode::Timeout, LogicCode::Expired] {
                assert_eq!(
                    halves(&PageFault::Unwritten(logic(deadline)), room),
                    room,
                    "{deadline:?}"
                );
            }
            for other in [
                logic(LogicCode::Error),
                logic(LogicCode::Contract),
                LogicFault::Db {
                    step: "s".into(),
                    error: zn_sql::DbError::Decode("x".into()),
                },
                LogicFault::Value {
                    model: "m".into(),
                    field: "f".into(),
                    message: "x".into(),
                },
                LogicFault::Relied {
                    model: "m".into(),
                    job: Some(7),
                },
            ] {
                let shown = other.to_string();
                assert!(!halves(&PageFault::Unwritten(other), room), "{shown}");
            }
            // After the write (the read behind a short write answering `ZN-S335`, say): never.
            for after in [
                memory(),
                budget(),
                logic(LogicCode::Timeout),
                logic(LogicCode::Memory),
            ] {
                let shown = after.to_string();
                assert!(!halves(&PageFault::Written(after), room), "{shown}");
            }
        }
        assert_eq!(Halving::default(), Halving::Request);
    }

    #[test]
    fn a_walk_counts_its_last_trys_rows_and_every_trys_pages() {
        let mut w = Walked::default();
        // First try: a full page, then a short one; unsettled.
        w.retry();
        w.page(100);
        w.page(40);
        assert_eq!(
            w,
            Walked {
                rows: 140,
                pages: 2
            }
        );
        // Second try: one full page and the empty last one; its rows alone stay.
        w.retry();
        w.page(100);
        w.page(0);
        assert_eq!(
            w,
            Walked {
                rows: 100,
                pages: 4
            }
        );
    }

    fn id(name: &str) -> Ident {
        Ident::new(name).unwrap_or_else(|e| panic!("{e:?}"))
    }

    fn fit(column: &str, at: u16) -> Fit {
        Fit {
            column: id(column),
            currency: id("currency"),
            table: zn_sql::query::CurrencyTable {
                table: id("base_currency"),
                decimals: id("decimals"),
            },
            at,
        }
    }

    /// `(model, currency, fitted columns, rows)` of what [`Refits::take`] answers.
    type Taken = (u8, String, Vec<String>, Vec<(i64, Vec<Option<Value>>)>);

    fn taken(refits: &mut Refits<u8>) -> Vec<Taken> {
        refits
            .take()
            .into_iter()
            .map(|(m, c, fits, rows)| {
                let fits = fits.iter().map(|f| f.column.as_str().to_owned()).collect();
                (m, c.as_str().to_owned(), fits, rows)
            })
            .collect()
    }

    #[test]
    fn a_refit_a_recompute_writes_is_settled_and_the_rest_waits_for_the_end() {
        let mut refits: Refits<u8> = Refits::new();
        let currency = id("currency");
        let (total, fee) = (fit("total", 3), fit("fee", 4));
        let yen = Some(Value::Int(7));
        // Rows 1 and 2 wait for `total` and `fee`, row 3 of another model for `total`.
        refits.add(
            1,
            &currency,
            &[(1, yen.clone()), (2, yen.clone())],
            &[total.clone(), fee.clone()],
        );
        refits.add(
            2,
            &currency,
            &[(3, yen.clone())],
            std::slice::from_ref(&total),
        );
        // A later switch with nothing deferred moves a waiting row's currency, adds no row.
        refits.add(
            1,
            &currency,
            &[(2, Some(Value::Int(8))), (9, yen.clone())],
            &[],
        );
        // The recompute wrote `total` of rows 1 and 3 on model 1 (3 is not waiting there), and
        // `fee` of row 1: row 1 has nothing left, row 2 still waits for both.
        refits.written(1, &[&total.column], &[1, 3]);
        refits.written(1, &[&fee.column], &[1]);
        assert_eq!(
            taken(&mut refits),
            [
                (
                    1,
                    "currency".into(),
                    vec!["total".into(), "fee".into()],
                    vec![(2, vec![Some(Value::Int(8))])]
                ),
                (
                    2,
                    "currency".into(),
                    vec!["total".into()],
                    vec![(3, vec![yen.clone()])]
                ),
            ]
        );
        assert_eq!(taken(&mut refits), [], "taken once");
        // A model whose every row a recompute settled sends nothing, and only the columns some row
        // still waits for are re-fitted.
        refits.add(
            1,
            &currency,
            &[(1, yen.clone())],
            std::slice::from_ref(&total),
        );
        refits.add(
            1,
            &currency,
            &[(2, yen.clone())],
            std::slice::from_ref(&fee),
        );
        refits.written(1, &[&total.column], &[1]);
        assert_eq!(
            taken(&mut refits),
            [(
                1,
                "currency".into(),
                vec!["fee".into()],
                vec![(2, vec![yen.clone()])]
            )]
        );
        refits.add(
            1,
            &currency,
            &[(1, yen.clone())],
            std::slice::from_ref(&total),
        );
        refits.written(1, &[&total.column], &[1]);
        assert_eq!(taken(&mut refits), []);
        // Nothing waiting: a write changes nothing, a move adds nothing.
        refits.written(1, &[&total.column], &[1]);
        refits.add(1, &currency, &[(1, yen)], &[]);
        assert_eq!(taken(&mut refits), []);
    }

    #[test]
    fn a_left_refit_touches_only_rows_still_at_the_currency_the_write_left() {
        let currency = id("currency");
        let at = |c: &str| Col {
            alias: id(ROOT_ALIAS),
            column: id(c),
        };
        let yen = Value::Int(7);
        let pairs = Cond::RowIn {
            cols: vec![at("id"), at("currency")],
            rows: vec![vec![Value::Int(1), yen.clone()]],
        };
        let empty = Cond::And(vec![
            Cond::In {
                col: at("id"),
                values: vec![Value::Int(2)],
                negated: false,
            },
            Cond::IsNull {
                col: at("currency"),
                negated: false,
            },
        ]);
        let one = |r: i64, v: Option<Value>| (r, vec![v]);
        assert_eq!(
            still_at(&currency, &[one(1, Some(yen.clone()))]).ok(),
            Some(pairs.clone())
        );
        assert_eq!(
            still_at(&currency, &[one(2, None)]).ok(),
            Some(empty.clone())
        );
        assert_eq!(
            still_at(&currency, &[one(1, Some(yen)), one(2, None)]).ok(),
            Some(Cond::Or(vec![pairs, empty]))
        );
    }

    /// Against Postgres as `zn_app` with row-level security forced: a left page sent with rows at
    /// the currency their write left (7, and none) and rows whose stored currency moved since (to 9,
    /// and from none to 5) touches only the first two; the moved ones keep what they hold now.
    #[tokio::test]
    async fn a_left_refit_page_never_moves_a_currency_back()
    -> Result<(), Box<dyn std::error::Error>> {
        let p = zn_sql::TENANT_POLICY_EXPR;
        let t = zn_testkit::TestDb::new(
            "logic_left_refit",
            &format!(
                "CREATE TABLE left_refit (tenant_id bigint NOT NULL, id bigint NOT NULL,
                   currency bigint, PRIMARY KEY (tenant_id, id));
                 INSERT INTO left_refit VALUES (1, 1, 7), (1, 2, 9), (1, 3, NULL), (1, 4, 5);
                 ALTER TABLE left_refit ENABLE ROW LEVEL SECURITY;
                 ALTER TABLE left_refit FORCE ROW LEVEL SECURITY;
                 CREATE POLICY tenant ON left_refit USING ({p}) WITH CHECK ({p});"
            ),
        )
        .await?;
        let tenant = zn_sql::query::TenantId(1);
        let currency = id("currency");
        let at = |c: &str| Col {
            alias: id(ROOT_ALIAS),
            column: id(c),
        };
        let seven = Some(Value::Int(7));
        let rows = [
            (1, vec![seven.clone()]),
            (2, vec![seven]),
            (3, vec![None]),
            (4, vec![None]),
        ];
        let tx = t.db().begin(tenant).await?;
        let update = left_update(tenant, &id("left_refit"), &currency, &[], &rows)?;
        assert_eq!(tx.update(&update).await?, 2, "rows 1 and 3 only");
        let stored = tx
            .select(&Select {
                tenant,
                from: TableRef {
                    table: id("left_refit"),
                    alias: id(ROOT_ALIAS),
                },
                columns: vec![at("id"), at("currency")],
                filter: Cond::True,
                order: vec![zn_sql::query::OrderBy {
                    col: at("id"),
                    dir: zn_sql::query::Dir::Asc,
                    nulls_first: false,
                }],
                limit: Some(10),
                offset: None,
            })
            .await?;
        tx.commit().await?;
        assert_eq!(
            stored,
            [
                vec![Some(Value::Int(1)), Some(Value::Int(7))],
                vec![Some(Value::Int(2)), Some(Value::Int(9))],
                vec![Some(Value::Int(3)), None],
                vec![Some(Value::Int(4)), Some(Value::Int(5))],
            ]
        );
        Ok(())
    }

    /// With a money column to fit (#940): the left page re-fits a row's amount to the currency it
    /// keeps through `zn_money_fit` (17.00 in a currency of 0 digits is stored as 17) and refuses
    /// one that does not fit (10.50: `ZNM01` at the fit's field), leaving it as it was.
    #[tokio::test]
    async fn a_left_refit_page_fits_the_money_to_the_currency_it_keeps()
    -> Result<(), Box<dyn std::error::Error>> {
        let p = zn_sql::TENANT_POLICY_EXPR;
        let t = zn_testkit::TestDb::new(
            "logic_left_fit",
            &format!(
                "CREATE TABLE base_currency (tenant_id bigint NOT NULL, id bigint NOT NULL,
                   decimals bigint, PRIMARY KEY (tenant_id, id));
                 INSERT INTO base_currency VALUES (1, 7, 0);
                 CREATE TABLE left_fit (tenant_id bigint NOT NULL, id bigint NOT NULL,
                   currency bigint, amount numeric, PRIMARY KEY (tenant_id, id));
                 INSERT INTO left_fit VALUES (1, 1, 7, 17.00), (1, 2, 7, 10.50);
                 ALTER TABLE base_currency ENABLE ROW LEVEL SECURITY;
                 ALTER TABLE base_currency FORCE ROW LEVEL SECURITY;
                 CREATE POLICY tenant ON base_currency USING ({p}) WITH CHECK ({p});
                 ALTER TABLE left_fit ENABLE ROW LEVEL SECURITY;
                 ALTER TABLE left_fit FORCE ROW LEVEL SECURITY;
                 CREATE POLICY tenant ON left_fit USING ({p}) WITH CHECK ({p});"
            ),
        )
        .await?;
        let m = zn_sql::control::Migrator::connect(t.owner_url(), 2000).await?;
        m.lock().await?;
        m.ensure_ledger().await?;
        let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
        for entry in zn_sql::money::framework_migrations(&zn_sql::ddl::AppRole::new(id(&app))?)? {
            m.apply(&entry).await?;
        }
        m.unlock().await?;
        let tenant = zn_sql::query::TenantId(1);
        let table = id("left_fit");
        let currency = id("currency");
        let money = [fit("amount", 3)];
        let row = |i: i64| [(i, vec![Some(Value::Int(7))])];
        let tx = t.db().begin(tenant).await?;
        let update = left_update(tenant, &table, &currency, &money, &row(1))?;
        assert_eq!(tx.update(&update).await?, 1);
        let refused = left_update(tenant, &table, &currency, &money, &row(2))?;
        let e = tx.update(&refused).await.err().ok_or("10.50 fitted")?;
        assert!(
            matches!(
                e,
                zn_sql::DbError::Money {
                    state: zn_sql::money::MoneyState::Fit,
                    at: Some(3),
                    ..
                }
            ),
            "{e:?}"
        );
        tx.rollback().await?;
        let tx = t.db().begin(tenant).await?;
        tx.update(&update).await?;
        let at = |c: &str| Col {
            alias: id(ROOT_ALIAS),
            column: id(c),
        };
        let stored = tx
            .select(&Select {
                tenant,
                from: TableRef {
                    table,
                    alias: id(ROOT_ALIAS),
                },
                columns: vec![at("id"), at("amount")],
                filter: Cond::True,
                order: vec![zn_sql::query::OrderBy {
                    col: at("id"),
                    dir: zn_sql::query::Dir::Asc,
                    nulls_first: false,
                }],
                limit: Some(10),
                offset: None,
            })
            .await?;
        tx.commit().await?;
        let decimal = |d: &str| Some(Value::Decimal(d.to_owned()));
        assert_eq!(
            stored,
            [
                vec![Some(Value::Int(1)), decimal("17")],
                vec![Some(Value::Int(2)), decimal("10.50")],
            ]
        );
        Ok(())
    }

    /// The models a delete reaches past its roots, the roots' own only when it hangs from itself,
    /// and those two deletes may reach a row of after emptying one of its references.
    #[test]
    fn a_delete_names_the_models_it_reaches_past_its_roots() -> Result<(), LogicFault> {
        let plain = walk_registry();
        let named = |reg: &Registry, root: &str| -> Result<Vec<(String, bool)>, LogicFault> {
            Ok(delete_reaches(&Plan::new(reg), walk_model(reg, root))?
                .into_iter()
                .map(|r| {
                    let id = reg.get(r.model).map_or("?", |m| m.id.as_str());
                    (id.trim_start_matches("walk:").to_owned(), r.twice)
                })
                .collect())
        };
        let once = |names: &[&str]| -> Vec<(String, bool)> {
            names.iter().map(|n| ((*n).to_owned(), false)).collect()
        };
        for (root, reached) in [
            ("head", vec!["line", "part", "mark"]),
            ("line", vec!["part", "mark"]),
            ("part", vec!["part"]),
            ("mark", vec![]),
            ("other", vec![]),
        ] {
            assert_eq!(named(&plain, root)?, once(&reached), "{root}");
        }
        // A second reference, emptied or deleting, beside one that is emptied.
        for on_delete in ["set_null", "cascade"] {
            let reg = walk_with(vec![to("second", "line", on_delete)]);
            let reached = named(&reg, "line")?;
            assert!(reached.contains(&("mark".to_owned(), true)), "{reached:?}");
            assert!(reached.contains(&("part".to_owned(), false)), "{reached:?}");
        }
        Ok(())
    }

    /// The walk's lock is asked for every tag of a model that is judged, emptied references too, once.
    #[test]
    fn a_walk_locks_the_rows_it_judges() -> Result<(), LogicFault> {
        let reg = walk_registry();
        let plan = Plan::new(&reg);
        let (_, meanings) = reach_edges(&plan, walk_model(&reg, "head"))?;
        let own = HashSet::new();
        let tags = |judged: &[&str]| -> Result<BTreeSet<ModelRef>, LogicFault> {
            let conditions = judged
                .iter()
                .map(|name| (walk_model(&reg, name), Cond::True))
                .collect();
            let kept = Kept {
                conditions: &conditions,
                own: &own,
            };
            let tags = judged_tags(&meanings, &kept)?;
            let models: BTreeSet<ModelRef> = tags
                .iter()
                .filter_map(|t| meanings.get(usize::try_from(*t).ok()?))
                .map(Meaning::model)
                .collect();
            assert_eq!(models.len(), tags.len(), "one tag each");
            Ok(models)
        };
        let of = |names: &[&str]| -> BTreeSet<ModelRef> {
            names.iter().map(|n| walk_model(&reg, n)).collect()
        };
        assert_eq!(tags(&[])?, of(&[]), "no condition");
        assert_eq!(tags(&["mark"])?, of(&["mark"]), "emptied");
        assert_eq!(tags(&["line", "part"])?, of(&["part", "line"]), "deleted");
        assert_eq!(
            tags(&["head"])?,
            of(&[]),
            "the roots are the caller's to judge"
        );
        Ok(())
    }

    /// A page's rows are judged by model, each once, without the roots and the write's own rows.
    #[test]
    fn a_page_judges_each_row_once_without_the_roots_and_the_writes_own() {
        let reg = walk_registry();
        let at = |name: &str| walk_model(&reg, name);
        let meanings = [
            Meaning::Deleted(at("part")),
            Meaning::Emptied(at("mark"), "line".to_owned()),
            Meaning::Emptied(at("mark"), "second".to_owned()),
            Meaning::Deleted(at("line")),
        ];
        let conditions = BTreeMap::from([(at("part"), Cond::True), (at("mark"), Cond::True)]);
        let own = HashSet::from([(at("mark"), 8), (at("part"), 9), (at("line"), 7)]);
        let kept = Kept {
            conditions: &conditions,
            own: &own,
        };
        // Part 1 is the root, 2 and 9 hang from it; mark 7 is reached twice; line 7 has no condition.
        let rows = [
            (0, 1),
            (0, 2),
            (0, 9),
            (1, 7),
            (1, 8),
            (2, 7),
            (2, 1),
            (3, 7),
            (4, 5),
        ];
        assert_eq!(
            judged(&[1], &meanings, &kept, &rows),
            BTreeMap::from([
                (at("part"), BTreeSet::from([2])),
                (at("mark"), BTreeSet::from([1, 7])),
            ])
        );
        let none = BTreeMap::new();
        let kept = Kept {
            conditions: &none,
            own: &own,
        };
        assert_eq!(judged(&[1], &meanings, &kept, &rows), BTreeMap::new());
    }

    /// A `children` field of the module `walk`: the rows of `target` whose `inverse` names the record.
    fn from(name: &str, target: &str, inverse: &str) -> Json {
        json!({"name": name, "label": name, "help": "The rows naming it",
               "type": {"kind": "children", "target": format!("walk:{target}"), "inverse": inverse}})
    }

    /// The lock is asked for the rows naming an owner they were not reached by, and for no others: what a
    /// plain order and its lines cost stays as it was.
    #[test]
    fn a_walk_locks_the_rows_that_name_another_owner() -> Result<(), LogicFault> {
        let reg = walk_plus(&[
            ("head", from("lines", "line", "head")),
            ("head", from("parts", "part", "head")),
            ("line", from("marks", "mark", "line")),
            ("line", to("lot", "other", "set_null")),
            ("other", from("lines", "line", "lot")),
            ("mark", to("lot", "other", "set_null")),
            ("other", from("marks", "mark", "lot")),
        ]);
        let of = |name: &str| walk_model(&reg, name);
        let emptied = || Meaning::Emptied(of("mark"), "line".to_owned());
        for (owner, path, taken) in [
            // Reached by the reference that names the owner: a row that leaves it is not deleted.
            ("head", "lines.title", vec![]),
            ("head", "lines.marks.title", vec![]),
            ("head", "lines.marks.line", vec![]),
            // By that reference or another one: it may leave the first and still go.
            ("head", "parts.title", vec![Meaning::Deleted(of("part"))]),
            // Reached by one reference, naming its owner in another.
            ("other", "lines.title", vec![Meaning::Deleted(of("line"))]),
            ("other", "marks.line", vec![emptied()]),
            // Emptying the reference changes nothing that owner reads.
            ("other", "marks.title", vec![]),
            // The owner names the row, or is the row: a move of the row changes neither.
            ("mark", "line.title", vec![]),
            ("line", "title", vec![]),
        ] {
            let plan = Plan::new(&reg).with_path(&reg, of(owner), path);
            let (edges, meanings) = reach_edges(&plan, of("head"))?;
            let tags = owner_tags(&reg, &plan, &edges, &meanings);
            let named: Vec<&Meaning> = tags
                .iter()
                .filter_map(|t| meanings.get(usize::try_from(*t).ok()?))
                .collect();
            assert_eq!(named, taken.iter().collect::<Vec<_>>(), "{owner}: {path}");
        }
        Ok(())
    }

    /// Only the rows of the tags asked for that the walk's lock left out are locked with a page, a row
    /// two tags name once.
    #[test]
    fn a_page_locks_only_the_rows_the_walks_lock_left() {
        let reg = walk_registry();
        let at = |name: &str| walk_model(&reg, name);
        let meanings = [
            Meaning::Deleted(at("head")),
            Meaning::Deleted(at("line")),
            Meaning::Emptied(at("mark"), "line".to_owned()),
            Meaning::Emptied(at("mark"), "second".to_owned()),
        ];
        let rows = [(0, 1), (1, 10), (2, 20), (3, 20), (3, 21), (1, 11)];
        let marks = || (at("mark"), BTreeSet::from([20, 21]));
        let left = |tags: &[i64], held: &[i64]| {
            left_by_lock(&meanings, tags, |t| held.contains(&t), &rows)
        };
        assert_eq!(left(&[1, 2, 3], &[0, 1]), BTreeMap::from([marks()]));
        assert_eq!(
            left(&[1, 2, 3], &[]),
            BTreeMap::from([(at("line"), BTreeSet::from([10, 11])), marks()]),
            "past the cap nothing is held"
        );
        assert_eq!(left(&[1, 2, 3], &[0, 1, 2, 3]), BTreeMap::new());
        assert_eq!(left(&[], &[]), BTreeMap::new());
        assert_eq!(left(&[9], &[]), BTreeMap::new(), "a tag that means nothing");
    }

    /// A row leaves the record its stored reference names when the new value names another or none.
    #[test]
    fn a_row_leaves_the_record_its_new_reference_no_longer_names() {
        let [terms, party] =
            ["terms", "party"].map(|c| ident(c).unwrap_or_else(|e| panic!("{c}: {e:?}")));
        let columns = [terms, party.clone()];
        let row = |to: Option<i64>| vec![Some(Value::Text("t".into())), to.map(Value::Int)];
        let current = HashMap::from([
            (1, row(Some(5))),
            (2, row(Some(6))),
            (3, row(Some(7))),
            (4, row(None)),
            (5, row(Some(6))),
        ]);
        // Row 1 moves, 2 and 5 leave one record, 3 stays, 4 had none, 6 was not read.
        let rows = [
            (1, row(Some(8))),
            (2, row(None)),
            (3, row(Some(7))),
            (4, row(Some(9))),
            (5, row(Some(8))),
            (6, row(Some(9))),
        ];
        assert_eq!(
            left_by(&columns, &party, &rows, &current),
            BTreeSet::from([5, 6])
        );
        // A group that does not write the reference.
        assert_eq!(
            left_by(&columns[..1], &party, &rows, &current),
            BTreeSet::new()
        );
    }

    /// A write takes its rows alone only when it writes what is read through a reference.
    #[test]
    fn rows_are_taken_alone_for_a_value_read_through_a_reference() {
        assert_eq!(written_lock(true), RowLock::Update);
        assert_eq!(written_lock(false), RowLock::NoKeyUpdate);
    }

    /// A delete takes the rows it empties alone when what they lose is read by naming them: not when
    /// something else of them is, nor when they are reached by a reference of their own.
    #[test]
    fn a_walk_takes_alone_the_rows_whose_emptied_reference_is_read_by_name()
    -> Result<(), LogicFault> {
        let reg = walk_plus(&[
            ("other", to("mark", "mark", "set_null")),
            ("line", from("marks", "mark", "line")),
        ]);
        let of = |name: &str| walk_model(&reg, name);
        let emptied = Meaning::Emptied(of("mark"), "line".to_owned());
        for (owner, path, taken) in [
            ("other", "mark.line", vec![&emptied]),
            ("other", "mark.line.title", vec![&emptied]),
            ("other", "mark.title", vec![]),
            ("line", "marks.line", vec![]),
            ("mark", "line.title", vec![]),
        ] {
            let plan = Plan::new(&reg).with_path(&reg, of(owner), path);
            let (_, meanings) = reach_edges(&plan, of("head"))?;
            let tags = emptied_tags(&plan, &meanings)?;
            let named: Vec<&Meaning> = tags
                .iter()
                .filter_map(|t| meanings.get(usize::try_from(*t).ok()?))
                .collect();
            assert_eq!(named, taken, "{owner}: {path}");
        }
        Ok(())
    }
}
