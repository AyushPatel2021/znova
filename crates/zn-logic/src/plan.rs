//! Which logic runs when records change (docs/decisions.md 2.2), worked out once per installation.
//!
//! - Calls are grouped by (model, declaring module, function), never by function name alone: two
//!   modules may export the same name. A group's batch holds the union of its fields' `depends`, and
//!   its result one column per field naming the function.
//! - A model's stored computes run in dependency order: a group after the groups computing a field its
//!   `depends` name on the same model. A settle orders the groups of every model by [`Plan::rank`].
//! - Every `depends` path of a stored compute or a logic constraint is watched at each model it passes
//!   through: a change to the field the path reads next there (or, past a `children` hop, to the
//!   inverse reference that ties a row to its parent) makes the owner rows reached by walking the path
//!   back due for a recompute or a check.
//! - A model's stored formula computes are compiled once, here, to `zn_sql::query::Expr` on the
//!   row at [`ROOT_ALIAS`], in dependency order ([`Plan::formulas`]), for the SQL formula path: a
//!   statement that computes several inlines an earlier one where a later one reads it. No
//!   production write reads that path yet; the settle computes formulas in the logic bundle (#938).
//!   Building a plan sends nothing.

use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap, HashMap, HashSet};
use std::hash::{BuildHasherDefault, DefaultHasher};

use zn_engine::compile::{CompileError, Compiler, ROOT_ALIAS};
use zn_engine::manifest::{Constraint, FieldKind, OnDelete};
use zn_engine::registry::{Model, ModelRef, Registry};
use zn_sql::Ident;
use zn_sql::query::Expr;

use crate::effects::{Change, applies};

/// The trigger of a watch only a delete of the watched rows sets off (no field has this name: `id`
/// is a system column, never written).
pub const DELETED: &str = "id";

/// One call per batch: the fields of `model` naming `function` of `module`'s bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub module: String,
    pub function: String,
    /// Fields the result holds, in declaration order.
    pub fields: Vec<String>,
    /// The union of their `depends` (empty for function defaults), sorted.
    pub depends: Vec<String>,
}

/// One step of a path: `field` of model `from`, a relation to model `to`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Hop {
    pub from: ModelRef,
    pub field: String,
    pub to: ModelRef,
}

/// What a watch makes due.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Target {
    /// The group at this index of [`Plan::computes`] of the owner.
    Compute(usize),
    /// The constraint at this index of the owner's `constraints` (a logic constraint).
    Constraint(usize),
}

/// A change to one of `triggers` on rows of the watched model makes the `owner` rows reached by
/// walking `hops` backwards due for `target`. No hops: the changed rows are the owner rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watch {
    pub owner: ModelRef,
    pub target: Target,
    pub hops: Vec<Hop>,
    pub triggers: BTreeSet<String>,
    /// Whether the last hop is a `ref` or `ref_many`: the owners read the watched rows by naming them,
    /// so a row that names one may be open in another transaction ([`Plan::read_through`]).
    pub named: bool,
}

/// The logic of an installation, by model. Its maps hash with a fixed seed ([`FixedSeed`]): their
/// keys come from the installed registry (handles and manifest field names), never request input,
/// and a lookup costs the same in every process (#965).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    computes: HashMap<ModelRef, Vec<Group>, FixedSeed>,
    defaults: HashMap<ModelRef, Vec<Group>, FixedSeed>,
    watches: HashMap<ModelRef, Vec<Watch>, FixedSeed>,
    /// Stored formula computes by model: `(field, expression at ROOT_ALIAS)` in dependency order.
    formulas: HashMap<ModelRef, Vec<(String, Expr)>, FixedSeed>,
    /// Formulas that did not compile: never after a clean `zn check` (`ZN-F299`), kept so a caller
    /// can refuse to serve rather than skip one silently.
    formula_errors: Vec<CompileError>,
    /// The stored `ref` fields pointing at each model, for the walk of a delete.
    incoming: HashMap<ModelRef, Vec<Incoming>, FixedSeed>,
    /// The stored computed columns of every model, by table ([`Plan::stored_columns`]).
    stored: StoredColumns,
    /// The models some `ref_many` field targets ([`Plan::linked`]).
    linked: HashSet<ModelRef, FixedSeed>,
    /// Per owner and target: the watches that make it due ([`Plan::watchers`]), in registry model
    /// order then watch order. Built once with the plan, from the watches alone.
    watchers: HashMap<(ModelRef, Target), Vec<Watcher>, FixedSeed>,
    /// Every `ref` and `ref_many` field pointing at each model ([`Plan::referring`]).
    referring: HashMap<ModelRef, Vec<FieldAt>, FixedSeed>,
    /// Per group writing an amount in a currency another group of its model computes: those groups.
    /// Nearly always empty.
    currencies: HashMap<(ModelRef, usize), Vec<usize>, FixedSeed>,
    /// The rank of each of a model's compute groups ([`Plan::rank`]).
    ranks: Vec<usize>,
    /// Where the ranks of a model's groups start in `ranks`; no entry without groups.
    rank_starts: HashMap<ModelRef, usize, FixedSeed>,
    /// Per group computing a reference that is the inverse of a `children` field: the watches that
    /// step through that field last ([`Plan::reparents`]). Nearly always empty.
    reparents: HashMap<(ModelRef, usize), Vec<usize>, FixedSeed>,
    /// Per model: the models it refers to whose rows the settle of a create of it may lock `FOR UPDATE`
    /// ([`Plan::taken_alone`]), sorted. Nearly always empty.
    alone: HashMap<ModelRef, Vec<ModelRef>, FixedSeed>,
}

/// The hasher of the plan's maps: std's `SipHash` with its fixed keys (`DefaultHasher::new`), so
/// where a key lands, and with it what a lookup costs, is the same in every process. The random
/// seed of `RandomState` guards maps keyed by input against collision floods; these keys come from the
/// installed registry (handles and manifest field names), never request input.
type FixedSeed = BuildHasherDefault<DefaultHasher>;

/// The stored computed columns by table, each with the compute group writing it (the model and the
/// index in its [`Plan::computes`]): [`Plan::stored_columns`].
pub type StoredColumns = HashMap<Ident, HashMap<Ident, (ModelRef, usize)>>;

/// A field of a model: the model and the field's index in its `fields()`.
pub type FieldAt = (ModelRef, usize);

/// Groups the fields `pick` selects by (declaring module, function), in declaration order.
fn grouped(
    model: &Model,
    pick: impl Fn(&zn_engine::registry::Field) -> Option<(&str, &[String])>,
) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for field in model.fields() {
        let Some((function, depends)) = pick(field) else {
            continue;
        };
        let at = groups
            .iter()
            .position(|g| g.module == field.origin.module && g.function == function);
        let index = if let Some(i) = at {
            i
        } else {
            groups.push(Group {
                module: field.origin.module.clone(),
                function: function.to_owned(),
                fields: Vec::new(),
                depends: Vec::new(),
            });
            groups.len() - 1
        };
        let Some(group) = groups.get_mut(index) else {
            continue;
        };
        group.fields.push(field.name.clone());
        group.depends.extend(depends.iter().cloned());
    }
    for g in &mut groups {
        g.depends.sort();
        g.depends.dedup();
    }
    groups
}

/// `groups` ordered so each runs after those computing a field its `depends` name directly; groups
/// in a cycle (which `zn check` refuses) keep their declaration order at the end.
fn ordered(groups: Vec<Group>) -> Vec<Group> {
    let mut left = groups;
    let mut out = Vec::with_capacity(left.len());
    while !left.is_empty() {
        let ready = left.iter().position(|g| {
            !g.depends.iter().any(|d| {
                left.iter()
                    .any(|other| other != g && other.fields.iter().any(|f| f == d))
            })
        });
        match ready {
            Some(i) => out.push(left.remove(i)),
            None => {
                out.append(&mut left);
            }
        }
    }
    out
}

impl Plan {
    #[must_use]
    pub fn new(registry: &Registry) -> Self {
        let mut plan = Self::default();
        // Owner by owner in registry order: `add` relies on it (an owner's watches end each list).
        for model in registry.models() {
            let computes = ordered(grouped(model, |f| {
                f.compute
                    .as_ref()
                    .filter(|c| c.store)
                    .map(|c| (c.function.as_str(), c.depends.as_slice()))
            }));
            let defaults = grouped(model, |f| {
                f.default_function.as_deref().map(|n| (n, &[][..]))
            });
            for (i, group) in computes.iter().enumerate() {
                for path in &group.depends {
                    plan.watch(registry, model, Target::Compute(i), path);
                }
            }
            for (i, constraint) in model.constraints.iter().enumerate() {
                if let Constraint::Logic { depends, .. } = constraint {
                    for path in depends {
                        plan.watch(registry, model, Target::Constraint(i), path);
                    }
                }
            }
            if !computes.is_empty() {
                plan.computes.insert(model.handle(), computes);
            }
            let formulas = plan.compile_formulas(registry, model);
            if !formulas.is_empty() {
                plan.formulas.insert(model.handle(), formulas);
            }
            if !defaults.is_empty() {
                plan.defaults.insert(model.handle(), defaults);
            }
            plan.add_incoming(model);
            plan.add_stored(model);
            plan.add_linked(model);
            plan.add_referring(model);
        }
        plan.index_watchers(registry);
        plan.index_ranks(registry);
        plan.index_alone(registry);
        plan
    }

    /// The model's stored computes, grouped and in dependency order.
    #[must_use]
    pub fn computes(&self, model: ModelRef) -> &[Group] {
        self.computes.get(&model).map_or(&[], Vec::as_slice)
    }

    /// The model's function defaults, grouped.
    #[must_use]
    pub fn defaults(&self, model: ModelRef) -> &[Group] {
        self.defaults.get(&model).map_or(&[], Vec::as_slice)
    }

    /// Every watch on rows of `model`.
    #[must_use]
    pub fn watches(&self, model: ModelRef) -> &[Watch] {
        self.watches.get(&model).map_or(&[], Vec::as_slice)
    }

    /// Watches `path` of `owner` for `target` at every model it passes through.
    fn watch(&mut self, registry: &Registry, owner: &Model, target: Target, path: &str) {
        let mut at = owner;
        let mut hops: Vec<Hop> = Vec::new();
        // Whether the last of `hops` is a reference or a link.
        let mut named = false;
        let parts: Vec<&str> = path.split('.').collect();
        for (i, part) in parts.iter().enumerate() {
            self.add(at.handle(), (owner.handle(), target), (&hops, named), part);
            let Some(field) = at.field(part) else {
                return;
            };
            let relation = matches!(
                field.kind,
                FieldKind::Ref { .. } | FieldKind::RefMany { .. } | FieldKind::Children { .. }
            );
            let Some(next) = field
                .target
                .filter(|_| relation)
                .and_then(|t| registry.get(t))
            else {
                return;
            };
            hops.push(Hop {
                from: at.handle(),
                field: (*part).to_owned(),
                to: next.handle(),
            });
            named = names_rows(&field.kind);
            // New, moved or deleted child rows show as a change of their inverse reference.
            if let FieldKind::Children { inverse, .. } = &field.kind {
                let owner = (owner.handle(), target);
                self.add(next.handle(), owner, (&hops, named), inverse);
            }
            if i + 1 == parts.len() {
                // A path ending in a relation still reads which records it reaches: deleting one
                // (its links cascade, or a `set_null` reference empties) makes the owner due.
                let owner = (owner.handle(), target);
                self.add(next.handle(), owner, (&hops, named), DELETED);
                return;
            }
            at = next;
        }
    }

    /// Adds `trigger` to the watch of `owner` for `target` at `at` over `hops` (`named`: the last is a
    /// reference or a link, [`Watch::named`]), a new one when there is none yet. The plan is built
    /// owner by owner, so `owner`'s watches at `at` are the end of its list: the search reads those
    /// alone, never the watches of the other owners, and the build stays linear however many owners
    /// watch `at` (#929).
    fn add(
        &mut self,
        at: ModelRef,
        (owner, target): (ModelRef, Target),
        (hops, named): (&[Hop], bool),
        trigger: &str,
    ) {
        let list = self.watches.entry(at).or_default();
        // Exact only while each owner adds in its own turn: a later owner's watch before this one
        // would hide this owner's earlier watches from the search and duplicate them.
        debug_assert!(
            list.last().is_none_or(|w| w.owner <= owner),
            "watches are added owner by owner, in registry order"
        );
        if let Some(w) = list
            .iter_mut()
            .rev()
            .take_while(|w| w.owner == owner)
            .find(|w| w.target == target && w.hops == hops)
        {
            w.triggers.insert(trigger.to_owned());
            return;
        }
        list.push(Watch {
            owner,
            target,
            hops: hops.to_vec(),
            triggers: BTreeSet::from([trigger.to_owned()]),
            named,
        });
    }

    // ── Formula computes (contracts-next 1.5) ──

    /// The model's stored formula computes as `(field, expression)`, compiled once per registry
    /// at [`ROOT_ALIAS`], in dependency order: a formula after the stored formulas it reads on the
    /// same row (a later expression reads the earlier column, which the statement inlines).
    #[must_use]
    pub fn formulas(&self, model: ModelRef) -> &[(String, Expr)] {
        self.formulas.get(&model).map_or(&[], Vec::as_slice)
    }

    /// Formulas that did not compile (empty after a clean `zn check`).
    #[must_use]
    pub fn formula_errors(&self) -> &[CompileError] {
        &self.formula_errors
    }

    fn compile_formulas(&mut self, registry: &Registry, model: &Model) -> Vec<(String, Expr)> {
        let Ok(root) = Ident::new(ROOT_ALIAS) else {
            return Vec::new();
        };
        let mut compiler = Compiler::for_formulas(registry);
        let mut done: Vec<(String, Expr)> = Vec::new();
        for field in model.fields() {
            let stored_formula = field
                .compute
                .as_ref()
                .is_some_and(|c| c.store && c.formula.is_some());
            if !stored_formula {
                continue;
            }
            match compiler.formula(model.handle(), &field.name, &root) {
                Ok(expr) => done.push((field.name.clone(), expr)),
                Err(errors) => self.formula_errors.extend(errors),
            }
        }
        formula_order(model, &root, done)
    }

    // ── What a delete reaches (docs/decisions.md 2.2 "On the write path, as built") ──

    /// The stored `ref` fields pointing at rows of `model`, in model then field order.
    #[must_use]
    pub fn incoming(&self, model: ModelRef) -> &[Incoming] {
        self.incoming.get(&model).map_or(&[], Vec::as_slice)
    }

    /// Records each stored `ref` field of `model` under the model it points at.
    fn add_incoming(&mut self, model: &Model) {
        for f in model.fields() {
            let (FieldKind::Ref { on_delete, .. }, Some(column), Some(target)) =
                (&f.kind, f.column(), f.target)
            else {
                continue;
            };
            self.incoming.entry(target).or_default().push(Incoming {
                from: model.handle(),
                field: f.name.clone(),
                table: model.table.clone(),
                column: column.clone(),
                on_delete: *on_delete,
            });
        }
    }

    // ── Stored computes by table (docs/decisions.md 2.3 "Writes in runs") ──

    /// The stored computed columns of every model, by table, each with the group writing it: what
    /// the write path settles before it judges a delete whose rules read one. Built with the plan,
    /// so it changes with the registry it was built from.
    #[must_use]
    pub fn stored_columns(&self) -> &StoredColumns {
        &self.stored
    }

    /// Records the stored computed columns of `model` under its table, group by group: its
    /// computes are inserted before. No stored compute can be missing, and so read as a plain
    /// column: [`Plan::new`] groups every field whose compute is stored, and [`grouped`] puts each
    /// field it picks in exactly one group. In the same pass, for a group writing an amount in a
    /// currency another group computes, that group.
    fn add_stored(&mut self, model: &Model) {
        let at = model.handle();
        let groups = self.computes.get(&at).map_or(&[][..], Vec::as_slice);
        if groups.is_empty() {
            return;
        }
        let columns = self.stored.entry(model.table.clone()).or_default();
        for (i, group) in groups.iter().enumerate() {
            for name in &group.fields {
                let Some(field) = model.field(name) else {
                    continue;
                };
                if let Some(column) = field.column() {
                    columns.insert(column.clone(), (at, i));
                }
                if let FieldKind::Money { currency } = &field.kind
                    && let Some(c) = groups
                        .iter()
                        .position(|g| g.fields.iter().any(|f| f == currency))
                    // Its own group writes both in one statement.
                    && c != i
                {
                    self.currencies.entry((at, i)).or_default().push(c);
                }
            }
        }
    }

    // ── Link targets | rows attached during a delete's walk (#741) ──

    /// Whether some `ref_many` field targets `model`: its link rows go with a deleted row of it by
    /// the database's cascade, so a delete's walk locks such rows before it reads them
    /// (docs/decisions.md 2.2 "Rows attached during a walk").
    #[must_use]
    pub fn linked(&self, model: ModelRef) -> bool {
        self.linked.contains(&model)
    }

    /// Records the models `model`'s `ref_many` fields target.
    fn add_linked(&mut self, model: &Model) {
        for f in model.fields() {
            if let (FieldKind::RefMany { .. }, Some(target)) = (&f.kind, f.target) {
                self.linked.insert(target);
            }
        }
    }
}

/// Watches as `(owner model id, target, hop fields, triggers)`, for tests and diagnostics.
#[must_use]
pub fn describe(registry: &Registry, plan: &Plan, model: ModelRef) -> Vec<String> {
    let name = |m: ModelRef| registry.get(m).map_or("?", |m| m.id.as_str()).to_owned();
    let mut out: BTreeSet<String> = BTreeSet::new();
    for w in plan.watches(model) {
        let hops: Vec<&str> = w.hops.iter().map(|h| h.field.as_str()).collect();
        let triggers: Vec<&str> = w.triggers.iter().map(String::as_str).collect();
        out.insert(format!(
            "{} {:?} [{}] on {}",
            name(w.owner),
            w.target,
            hops.join("."),
            triggers.join(",")
        ));
    }
    out.into_iter().collect()
}

/// `formulas` ordered so each comes after the formulas of the list whose column it reads on the
/// row at `root`; a cycle (which `zn check` refuses) keeps declaration order at the end.
fn formula_order(
    model: &Model,
    root: &Ident,
    formulas: Vec<(String, Expr)>,
) -> Vec<(String, Expr)> {
    // Kahn's algorithm, the earliest declared ready formula first: linear in the formulas and the
    // columns they read (with a log factor for the ready queue).
    let by_column: HashMap<Ident, usize> = formulas
        .iter()
        .enumerate()
        .filter_map(|(i, (name, _))| {
            model
                .field(name)
                .and_then(|f| f.column())
                .map(|c| (c.clone(), i))
        })
        .collect();
    let n = formulas.len();
    let mut readers: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut waiting = vec![0usize; n];
    for (i, (_, e)) in formulas.iter().enumerate() {
        let mut columns = Vec::new();
        root_columns(e, root, &mut columns);
        columns.sort();
        columns.dedup();
        for c in &columns {
            if let Some(&j) = by_column.get(c).filter(|&&j| j != i) {
                readers[j].push(i);
                waiting[i] += 1;
            }
        }
    }
    let mut ready: BinaryHeap<Reverse<usize>> =
        (0..n).filter(|&i| waiting[i] == 0).map(Reverse).collect();
    let mut order = Vec::with_capacity(n);
    while let Some(Reverse(i)) = ready.pop() {
        order.push(i);
        for &r in &readers[i] {
            waiting[r] -= 1;
            if waiting[r] == 0 {
                ready.push(Reverse(r));
            }
        }
    }
    // A cycle (refused by `zn check`, ZN-E275) keeps its declaration order at the end.
    let placed: HashSet<usize> = order.iter().copied().collect();
    order.extend((0..n).filter(|i| !placed.contains(i)));
    let mut slots: Vec<Option<(String, Expr)>> = formulas.into_iter().map(Some).collect();
    order
        .into_iter()
        .filter_map(|i| slots.get_mut(i).and_then(Option::take))
        .collect()
}

/// Every column of the row at `root` that `e` reads.
fn root_columns(e: &Expr, root: &Ident, out: &mut Vec<Ident>) {
    match e {
        Expr::Col { col, .. } => {
            if col.alias == *root {
                out.push(col.column.clone());
            }
        }
        Expr::Lit(_) => {}
        Expr::Add(a, b) | Expr::Sub(a, b) | Expr::Mul(a, b) => {
            root_columns(a, root, out);
            root_columns(b, root, out);
        }
        Expr::Div { num, den, .. } => {
            root_columns(num, root, out);
            root_columns(den, root, out);
        }
        Expr::Round { arg, .. } => root_columns(arg, root, out),
        Expr::Related(r) => {
            if r.column.alias == *root {
                out.push(r.column.column.clone());
            }
            root_columns(&r.value, root, out);
        }
        Expr::Sum(s) => {
            // A sum's currency check reads the target's currency on the row.
            if let Some(owner) = s.mix.as_ref().and_then(|m| m.owner.as_ref())
                && owner.alias == *root
            {
                out.push(owner.column.clone());
            }
            root_columns(&s.of, root, out);
        }
        Expr::Money(m) => {
            if m.currency.alias == *root {
                out.push(m.currency.column.clone());
            }
            root_columns(&m.value, root, out);
        }
    }
}

#[cfg(test)]
impl Plan {
    /// This plan plus a watch of `path` of `owner` for its constraint 0, its watchers indexed again.
    /// Like a build, it merges only into `owner`'s watches at the end of each list.
    pub(crate) fn with_path(mut self, registry: &Registry, owner: ModelRef, path: &str) -> Self {
        if let Some(m) = registry.get(owner) {
            self.watch(registry, m, Target::Constraint(0), path);
        }
        self.index_watchers(registry);
        self
    }
}

/// A stored `ref` field `field` of model `from` (column `column` of `table`), and what a delete of
/// the row it points at does to its row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Incoming {
    pub from: ModelRef,
    pub field: String,
    pub table: Ident,
    pub column: Ident,
    pub on_delete: OnDelete,
}

// ── Who watches a group | #929 ──

/// The groups waiting and the watches met that a walk of [`Plan::upstream`] makes room for before it
/// starts (a few hundred bytes): the reach of a usual compute fits, a larger one grows past it.
const WALK_ROOM: usize = 16;

/// A watch seen from what it makes due: the model it watches, its index in [`Plan::watches`] of
/// that model, and the groups of that model whose fields meet its triggers (their writes set it
/// off), sorted, each once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watcher {
    pub at: ModelRef,
    pub watch: usize,
    pub feeders: Vec<usize>,
}

/// What can make a group due within one settle: every group whose write reaches it through any
/// chain of watches (itself included), whether its own write reaches it again, and every watch on
/// the way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upstream<'p> {
    pub reached: BTreeSet<(ModelRef, usize)>,
    pub feeds_itself: bool,
    pub watches: Vec<(ModelRef, &'p Watch)>,
}

impl Plan {
    /// The watches that make `target` of `owner` due, in registry model order then watch order.
    #[must_use]
    pub fn watchers(&self, owner: ModelRef, target: Target) -> &[Watcher] {
        self.watchers
            .get(&(owner, target))
            .map_or(&[], Vec::as_slice)
    }

    /// What can make compute group `group` of `model` due ([`Upstream`]): a walk over
    /// [`Plan::watchers`] from it, each group reached once, in the size of what it reaches, never
    /// of the registry.
    #[must_use]
    pub fn upstream(&self, model: ModelRef, group: usize) -> Upstream<'_> {
        self.walk_upstream(model, group, &mut 0)
    }

    /// [`Plan::upstream`], counting in `visits` each group taken from the work list, each watcher
    /// and each feeder it reads: the whole work of the walk.
    fn walk_upstream(&self, model: ModelRef, group: usize, visits: &mut usize) -> Upstream<'_> {
        let start = (model, group);
        let mut reached = BTreeSet::from([start]);
        let mut feeds_itself = false;
        // Room for a usual walk up front: a list that grows calls `realloc`, which extends it in place
        // or moves it by what lies next to it on the heap, and that differs per process; a walk that
        // never grows costs the same in all (#965). `todo` never holds more than `reached`.
        let mut todo = Vec::with_capacity(WALK_ROOM);
        todo.push(start);
        let mut watches: Vec<(ModelRef, &Watch)> = Vec::with_capacity(WALK_ROOM);
        while let Some((owner, g)) = todo.pop() {
            *visits += 1;
            for w in self.watchers(owner, Target::Compute(g)) {
                *visits += 1;
                // Never misses: the index is built from these watches.
                let Some(watch) = self.watches(w.at).get(w.watch) else {
                    continue;
                };
                watches.push((w.at, watch));
                for &i in &w.feeders {
                    *visits += 1;
                    if (w.at, i) == start {
                        feeds_itself = true;
                    } else if reached.insert((w.at, i)) {
                        todo.push((w.at, i));
                    }
                }
            }
        }
        Upstream {
            reached,
            feeds_itself,
            watches,
        }
    }

    /// Indexes every watch under its owner and target, with the groups of the watched model whose
    /// fields meet its triggers. Linear in the models, the computed fields and the triggers; in
    /// registry order, so two plans of one registry compare equal.
    fn index_watchers(&mut self, registry: &Registry) {
        self.watchers.clear();
        self.reparents.clear();
        // The group of each computed field of the model at hand (a field is in exactly one group,
        // `grouped`), one map for every model.
        let mut by_field: HashMap<&str, usize, FixedSeed> = HashMap::default();
        for model in registry.models() {
            let at = model.handle();
            let Some(watches) = self.watches.get(&at) else {
                continue;
            };
            by_field.clear();
            for (i, g) in self
                .computes
                .get(&at)
                .map_or(&[][..], Vec::as_slice)
                .iter()
                .enumerate()
            {
                by_field.extend(g.fields.iter().map(|f| (f.as_str(), i)));
            }
            for (k, w) in watches.iter().enumerate() {
                let mut feeders: Vec<usize> = w
                    .triggers
                    .iter()
                    .filter_map(|t| by_field.get(t.as_str()).copied())
                    .collect();
                feeders.sort_unstable();
                feeders.dedup();
                // The inverse of a `children` step is a trigger, so without a feeder there is none.
                if !feeders.is_empty()
                    && let Some(&g) = last_inverse(registry, w).and_then(|f| by_field.get(f))
                {
                    self.reparents.entry((at, g)).or_default().push(k);
                }
                self.watchers
                    .entry((w.owner, w.target))
                    .or_default()
                    .push(Watcher {
                        at,
                        watch: k,
                        feeders,
                    });
            }
        }
    }
}

// ── What points at a model | #942 ──

impl Plan {
    /// Every `ref` and `ref_many` field pointing at rows of `model`, stored or not, in registry
    /// model then field order: what a delete of them may reach, read without a scan of the
    /// registry.
    #[must_use]
    pub fn referring(&self, model: ModelRef) -> &[FieldAt] {
        self.referring.get(&model).map_or(&[], Vec::as_slice)
    }

    /// Records each `ref` and `ref_many` field of `model` under the model it points at.
    fn add_referring(&mut self, model: &Model) {
        for (i, f) in model.fields().iter().enumerate() {
            if let (FieldKind::Ref { .. } | FieldKind::RefMany { .. }, Some(target)) =
                (&f.kind, f.target)
            {
                self.referring
                    .entry(target)
                    .or_default()
                    .push((model.handle(), i));
            }
        }
    }
}

// ── The order a settle runs compute groups in | docs/decisions.md 2.3 "One settle order" ──

impl Plan {
    /// When a settle runs group `group` of `model`: after every group of a lower rank. A group whose
    /// write can still change what this one reads, or the currency an amount it writes is fitted to,
    /// has a lower rank, however many groups lie between, unless the two feed each other: the groups
    /// of a loop share a rank. Groups of one rank that are in no loop together do not feed each other.
    #[must_use]
    pub fn rank(&self, model: ModelRef, group: usize) -> usize {
        self.rank_starts
            .get(&model)
            .filter(|_| group < self.computes(model).len())
            .and_then(|start| self.ranks.get(start + group))
            .copied()
            .unwrap_or_default()
    }

    /// What settles `groups` alone: those groups and every group that can still change what one of
    /// them reads or the currency an amount it writes is fitted to, through any number of groups. In
    /// the size of what it reaches.
    #[must_use]
    pub fn settling(
        &self,
        groups: impl IntoIterator<Item = (ModelRef, usize)>,
    ) -> BTreeSet<(ModelRef, usize)> {
        let mut all = BTreeSet::new();
        let mut todo: Vec<(ModelRef, usize)> = groups.into_iter().collect();
        while let Some((model, group)) = todo.pop() {
            if all.insert((model, group)) {
                todo.extend(self.before(model, group));
            }
        }
        all
    }

    /// The groups whose write can change what group `group` of `model` stores: those feeding a watch
    /// that makes it due, and the group computing the currency of an amount it writes. The amount's
    /// `depends` need not name its currency (`ZN-E473` asks it of logic functions, not of formulas),
    /// so the watches may miss that one. Some may come twice.
    fn before(
        &self,
        model: ModelRef,
        group: usize,
    ) -> impl Iterator<Item = (ModelRef, usize)> + '_ {
        let fed = self
            .watchers(model, Target::Compute(group))
            .iter()
            .flat_map(|w| w.feeders.iter().map(|&i| (w.at, i)));
        let currencies = self.currencies.get(&(model, group)).into_iter().flatten();
        fed.chain(currencies.map(move |&c| (model, c)))
    }

    /// Ranks every compute group ([`Plan::rank`]) from the indexed watches and currencies: the
    /// longest way to its loop, or to itself when it is in none ([`levels`]). Linear in the groups
    /// and what comes before each.
    fn index_ranks(&mut self, registry: &Registry) {
        // The groups numbered model by model: where each model's start.
        let mut starts: HashMap<ModelRef, usize, FixedSeed> =
            HashMap::with_capacity_and_hasher(self.computes.len(), FixedSeed::default());
        let mut groups = 0;
        for model in registry.models() {
            let count = self.computes(model.handle()).len();
            if count > 0 {
                starts.insert(model.handle(), groups);
                groups += count;
            }
        }
        let mut ends = Vec::with_capacity(groups);
        let mut before = Vec::with_capacity(groups);
        for model in registry.models() {
            let at = model.handle();
            for g in 0..self.computes(at).len() {
                before.extend(
                    self.before(at, g)
                        .filter_map(|(m, i)| starts.get(&m).map(|start| start + i)),
                );
                ends.push(before.len());
            }
        }
        self.ranks = levels(&ends, &before);
        self.rank_starts = starts;
    }
}

/// The level of each node of a graph: the longest way to it, counted in strongly connected
/// components, so the nodes of a loop share a level and every node before one of them, outside the
/// loop, has a lower one. The nodes before node `n` are `before[ends[n - 1]..ends[n]]` (from 0 for
/// the first). One depth-first walk (Tarjan's) against the edges finishes what comes before a loop
/// before the loop itself; without recursion, so a long chain takes no stack. Linear in nodes and
/// edges.
fn levels(ends: &[usize], before: &[usize]) -> Vec<usize> {
    const NEW: usize = usize::MAX;
    let edges = |n: usize| (if n == 0 { 0 } else { ends[n - 1] })..ends[n];
    let mut level = vec![NEW; ends.len()];
    // When each node was first met, and the earliest met node of its loop it is known to reach.
    let mut met = vec![NEW; ends.len()];
    let mut low = vec![NEW; ends.len()];
    let mut clock = 0;
    // The nodes met whose loop is not finished, and the walk: each node with its edges left.
    let mut open: Vec<usize> = Vec::new();
    let mut walk: Vec<(usize, std::ops::Range<usize>)> = Vec::new();
    for root in 0..ends.len() {
        if met[root] != NEW {
            continue;
        }
        let mut next = Some(root);
        while next.is_some() || !walk.is_empty() {
            if let Some(n) = next.take() {
                (met[n], low[n]) = (clock, clock);
                clock += 1;
                open.push(n);
                walk.push((n, edges(n)));
            }
            let Some((n, left)) = walk.last_mut() else {
                break;
            };
            let n = *n;
            if let Some(edge) = left.next() {
                let b = before[edge];
                if met[b] == NEW {
                    next = Some(b);
                } else if level[b] == NEW {
                    low[n] = low[n].min(met[b]);
                }
                continue;
            }
            walk.pop();
            if let Some(&(after, _)) = walk.last() {
                low[after] = low[after].min(low[n]);
            }
            if low[n] == met[n] {
                // The loop of `n` is what was met since it and is still open.
                let from = open.iter().rposition(|&o| o == n).unwrap_or_default();
                let own = open
                    .iter()
                    .skip(from)
                    .flat_map(|&o| edges(o))
                    .map(|edge| level[before[edge]])
                    .filter(|&l| l != NEW)
                    .map(|l| l + 1)
                    .max()
                    .unwrap_or_default();
                for o in open.drain(from..) {
                    level[o] = own;
                }
            }
        }
    }
    level
}

// ── A computed reference that moves its row to another owner | #999 ──

impl Plan {
    /// The watches on rows of `model`, by their index in [`Plan::watches`], whose owners hold those rows
    /// through a `children` field whose inverse group `group` computes: when its write changes that
    /// reference, the owner the row leaves is no longer found by walking back from it.
    #[must_use]
    pub fn reparents(&self, model: ModelRef, group: usize) -> &[usize] {
        self.reparents
            .get(&(model, group))
            .map_or(&[], Vec::as_slice)
    }
}

/// The reference of the rows `watch` watches that names the record they hang from, when its last step is
/// a `children` field: that field's inverse.
pub(crate) fn last_inverse<'r>(registry: &'r Registry, watch: &Watch) -> Option<&'r str> {
    let hop = watch.hops.last()?;
    match &registry.get(hop.from)?.field(&hop.field)?.kind {
        FieldKind::Children { inverse, .. } => Some(inverse),
        _ => None,
    }
}

// ── Values read through references | docs/decisions.md 2.2 "Values read through references", #998 ──

/// Whether a relation of `kind` names the rows it reaches from its own row or a link row, so that they
/// are read by naming them: a `ref` or a `ref_many`, not a `children` field.
pub(crate) fn names_rows(kind: &FieldKind) -> bool {
    matches!(kind, FieldKind::Ref { .. } | FieldKind::RefMany { .. })
}

/// Whether `hop` steps to rows its own row or a link row names ([`names_rows`]).
fn steps_by_name(registry: &Registry, hop: &Hop) -> bool {
    registry
        .get(hop.from)
        .and_then(|m| m.field(&hop.field))
        .is_some_and(|f| names_rows(&f.kind))
}

impl Plan {
    /// Whether a stored compute or a logic constraint reads one of `fields` of rows of `model` through a
    /// `ref` or `ref_many`. A write of such a field takes its rows alone (`FOR UPDATE`) before it looks
    /// for the rows that name them: each of those holds its record by key from its insert on, so the look
    /// that follows finds every one, also those another transaction had open (#998).
    #[must_use]
    pub fn read_through<'f>(
        &self,
        model: ModelRef,
        mut fields: impl Iterator<Item = &'f str>,
    ) -> bool {
        let named: Vec<&Watch> = self.watches(model).iter().filter(|w| w.named).collect();
        fields.any(|f| named.iter().any(|w| w.triggers.contains(f)))
    }

    /// Whether any field of `model` is read through a reference ([`Plan::read_through`]): what a write
    /// that does not say which fields it writes must expect.
    #[must_use]
    pub fn read_by_name(&self, model: ModelRef) -> bool {
        self.watches(model)
            .iter()
            .any(|w| w.named && w.triggers.iter().any(|t| t != DELETED))
    }

    /// Whether what reads one of `fields` of rows of `model` is two steps or more away. The look for it locks
    /// the rows in the middle ([`crate::Effects::note`]), so a write holds its own rows before it looks, as
    /// a delete, a run and a settle hold theirs: else it would hold the record above its row and want the
    /// row, and they the other way round.
    #[must_use]
    pub fn steps_over<'f>(
        &self,
        model: ModelRef,
        mut fields: impl Iterator<Item = &'f str>,
    ) -> bool {
        let far: Vec<&Watch> = (self.watches(model).iter())
            .filter(|w| w.hops.len() > 1)
            .collect();
        fields.any(|f| far.iter().any(|w| w.triggers.contains(f)))
    }

    /// Whether group `group` of `model` computes a field read through a reference
    /// ([`Plan::read_through`]).
    #[must_use]
    pub fn writes_read_through(&self, model: ModelRef, group: usize) -> bool {
        self.computes(model)
            .get(group)
            .is_some_and(|g| self.read_through(model, g.fields.iter().map(String::as_str)))
    }

    /// The models `model` refers to whose rows the settle of a create of `model` may lock `FOR UPDATE`,
    /// sorted. Two creates naming one such record would each hold it by key and each wait for the other,
    /// so a create locks it alone from the start ([`crate::prepare`]). Nearly always empty.
    #[must_use]
    pub fn taken_alone(&self, model: ModelRef) -> &[ModelRef] {
        self.alone.get(&model).map_or(&[], Vec::as_slice)
    }

    /// Fills [`Plan::taken_alone`] from the indexed watches. What can be taken alone at all is read once
    /// over the plan; only a model that refers to such a model is walked, in the size of what its
    /// creates set off.
    fn index_alone(&mut self, registry: &Registry) {
        let mut takable: BTreeSet<ModelRef> = BTreeSet::new();
        for model in registry.models() {
            let at = model.handle();
            if (0..self.computes(at).len()).any(|g| self.writes_read_through(at, g)) {
                takable.insert(at);
            }
            for w in self.watches(at) {
                takable.extend(middle_by_name(registry, w));
            }
        }
        if takable.is_empty() {
            return;
        }
        // By group, the watches its write sets off, each on the group's own model.
        let mut next: HashMap<(ModelRef, usize), Vec<usize>, FixedSeed> = HashMap::default();
        for w in self.watchers.values().flatten() {
            for &g in &w.feeders {
                next.entry((w.at, g)).or_default().push(w.watch);
            }
        }
        for model in registry.models() {
            let mut targets: Vec<ModelRef> = model
                .fields()
                .iter()
                .filter(|f| names_rows(&f.kind))
                .filter_map(|f| f.target)
                .filter(|t| takable.contains(t))
                .collect();
            if targets.is_empty() {
                continue;
            }
            let taken = self.taken_after_create(registry, model.handle(), &next);
            targets.retain(|t| taken.contains(t));
            targets.sort_unstable();
            targets.dedup();
            if !targets.is_empty() {
                self.alone.insert(model.handle(), targets);
            }
        }
    }

    /// The models whose rows the settle after a create of `model` may lock `FOR UPDATE`: those a group it
    /// makes due writes a field of that is read through a reference, and those a walk back steps over by
    /// name on its way. `next` holds the watches each group's write sets off.
    fn taken_after_create(
        &self,
        registry: &Registry,
        model: ModelRef,
        next: &HashMap<(ModelRef, usize), Vec<usize>, FixedSeed>,
    ) -> BTreeSet<ModelRef> {
        let mut taken = BTreeSet::new();
        let mut met: BTreeSet<(ModelRef, usize)> = BTreeSet::new();
        let mut todo: Vec<(ModelRef, usize)> = Vec::new();
        // Nothing names a new row yet, so a watch that steps back from it by name finds nothing.
        let mut set_off: Vec<&Watch> = self
            .watches(model)
            .iter()
            .filter(|w| !w.named && applies(w, &Change::Created))
            .collect();
        loop {
            for w in set_off.drain(..) {
                taken.extend(middle_by_name(registry, w));
                if let Target::Compute(g) = w.target
                    && met.insert((w.owner, g))
                {
                    todo.push((w.owner, g));
                }
            }
            let Some((at, g)) = todo.pop() else {
                break;
            };
            if self.writes_read_through(at, g) {
                taken.insert(at);
            }
            let after = next.get(&(at, g)).into_iter().flatten();
            set_off.extend(after.filter_map(|&k| self.watches(at).get(k)));
        }
        taken
    }
}

/// The models `watch` steps back over by name between its rows and its owner: a walk back locks those
/// rows before it looks for the rows that name them.
fn middle_by_name(registry: &Registry, watch: &Watch) -> impl Iterator<Item = ModelRef> {
    let middle = watch.hops.split_last().map_or(&[][..], |(_, rest)| rest);
    middle
        .iter()
        .filter(move |hop| steps_by_name(registry, hop))
        .map(|hop| hop.to)
}

#[cfg(test)]
mod tests;
