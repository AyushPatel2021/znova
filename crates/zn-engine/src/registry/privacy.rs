//! The person graph (docs/decisions.md 7.11 parts 1 and 3): from each person model, the `ref` edges an
//! erasure walks, in the order it walks them, and the order its deletes run. Fixed at build, so an
//! erasure's plan is a walk of known edges. Built in O(M + E) per person model for M models and E `ref`
//! fields (a breadth-first walk, then Kahn's algorithm over a heap for the delete order), and the cycles
//! of delete edges in O(M + E) once (Tarjan's strongly connected components, iterative), so registry
//! work stays linear in models and fields for each person model (rule 18); a cycle of delete edges
//! through a reference that is no cascade is refused here (`ZN-E265`).

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};

use super::{Field, Model, ModelRef, Registry};
use crate::check::{Finding, code};
use crate::manifest::{FieldKind, OnDelete, RetentionAction, Subject};

/// What an erasure does to the records found through one edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fate {
    /// Their personal fields are set to their erase values.
    Anonymise,
    /// They are deleted (anonymised under an anonymising request, or when a reference restricts it).
    Delete,
    /// They are kept: the module's reason, or `None` for an unanswered reference (from a model with no
    /// personal field, or to a model only reached from a person). A `set_null` reference loses its link
    /// when its target is deleted; nothing else of the record changes.
    Retain(Option<String>),
    /// The record goes as its parent does: the unanswered inverse of a `children` field of its target,
    /// or any `cascade` reference not answered `delete` (the database deletes it with its target).
    Follow,
}

impl Fate {
    /// The fate of one record reached through several edges: retain over anonymise over delete
    /// (`Delete` and `Follow` alike). `None` for no edge.
    #[must_use]
    pub fn prevailing<'a>(fates: impl IntoIterator<Item = &'a Fate>) -> Option<&'a Fate> {
        fates.into_iter().fold(None, |best, f| match best {
            Some(b) if b.rank() >= f.rank() => Some(b),
            _ => Some(f),
        })
    }

    fn rank(&self) -> u8 {
        match self {
            Self::Retain(_) => 2,
            Self::Anonymise => 1,
            Self::Delete | Self::Follow => 0,
        }
    }
}

/// One `ref` field an erasure walks: the records of `from` whose `field` points at a record of `to`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edge {
    /// The referring model.
    pub from: ModelRef,
    /// Its `ref` field.
    pub field: String,
    /// The model referred to: a person model, or a model an erasure reached from one.
    pub to: ModelRef,
    pub fate: Fate,
    /// What the database does to the referring records when the record referred to is deleted.
    pub on_delete: OnDelete,
}

impl Edge {
    /// Whether the edge reaches the referring records (every fate but `Retain`).
    #[must_use]
    pub fn reaches(&self) -> bool {
        !matches!(self.fate, Fate::Retain(_))
    }

    /// Whether the referring records can be deleted through this edge.
    #[must_use]
    pub fn deletes(&self) -> bool {
        matches!(self.fate, Fate::Delete | Fate::Follow)
    }
}

/// The plan of an erasure that starts at a record of `person`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Erasure {
    pub person: ModelRef,
    /// Every edge into the person model or a model reached from it, `Retain` edges included (their
    /// reasons go into the report, and their models' imports are reached), in walk order: an edge comes
    /// after the edge that reached its target.
    pub edges: Vec<Edge>,
    /// Every model the erasure reaches, the person model first, in walk order.
    pub reached: Vec<ModelRef>,
    /// For each model of `reached`, the index in `edges` of the edge that reached it first; `None` for
    /// the person model.
    pub via: Vec<Option<usize>>,
    /// The reached models in the order their deletes run: a model before every model it is deleted
    /// with (a delete or follow edge to it), so children go first and the person model, unless it
    /// refers to a reached model by a delete edge itself, last. A cycle of `cascade` refs, which the
    /// database deletes as one, cannot be ordered inside: the cycle's models sit together, every other
    /// model keeps its place.
    pub delete_order: Vec<ModelRef>,
}

impl Erasure {
    /// The edge that reached `model` first; `None` for the person model or a model not reached.
    #[must_use]
    pub fn reached_through(&self, model: ModelRef) -> Option<&Edge> {
        let at = self.reached.iter().position(|&m| m == model)?;
        self.via
            .get(at)
            .copied()
            .flatten()
            .and_then(|i| self.edges.get(i))
    }
}

/// What the registry keeps of the person graph.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Privacy {
    /// One per person model, in model order.
    pub(super) erasures: Vec<Erasure>,
    /// Models an anonymisation can reach: every model an erasure reaches (a blocked delete is
    /// anonymised instead) and every model whose retention policy anonymises.
    pub(super) anonymisable: HashSet<ModelRef>,
    /// Every model some erasure reaches, with the first erasure (an index into `erasures`) that does.
    pub(super) reached: HashMap<ModelRef, usize>,
}

/// The fate of a `ref` field of `from` and its `on_delete`, or `None` for a field that is not a
/// resolved `ref`. A `cascade` reference not answered `delete` follows its target: the database deletes
/// it whatever the answer, and `ZN-E264` refuses `anonymise` and `retain` on it.
fn fate(
    field: &Field,
    from: ModelRef,
    inverses: &HashSet<(ModelRef, &str)>,
) -> Option<(Fate, OnDelete)> {
    let FieldKind::Ref { on_delete, .. } = &field.kind else {
        return None;
    };
    field.target?;
    let fate = match (&field.subject, on_delete) {
        (Some(Subject::Delete), _) => Fate::Delete,
        (_, OnDelete::Cascade) => Fate::Follow,
        (Some(Subject::Anonymise), _) => Fate::Anonymise,
        (Some(Subject::Retain(reason)), _) => Fate::Retain(Some(reason.clone())),
        (None, _) if inverses.contains(&(from, field.name.as_str())) => Fate::Follow,
        (None, _) => Fate::Retain(None),
    };
    Some((fate, *on_delete))
}

/// Build the person graph of `reg` and report every group of models whose delete edges form a cycle.
pub(super) fn build(reg: &Registry, findings: &mut Vec<Finding>) -> Privacy {
    let edges = edges(reg);
    let mut into: HashMap<ModelRef, Vec<usize>> = HashMap::new();
    for (i, edge) in edges.iter().enumerate() {
        into.entry(edge.to).or_default().push(i);
    }
    let mut steps = 0;
    let mut privacy = Privacy::default();
    for model in reg.models().iter().filter(|m| m.person) {
        let erasure = walk(model.handle(), &edges, &into, &mut steps);
        let at = privacy.erasures.len();
        for &m in &erasure.reached {
            privacy.reached.entry(m).or_insert(at);
        }
        privacy.anonymisable.extend(erasure.reached.iter().copied());
        privacy.erasures.push(erasure);
    }
    for model in reg.models() {
        if model
            .retention
            .as_ref()
            .is_some_and(|r| r.action == RetentionAction::Anonymise)
        {
            privacy.anonymisable.insert(model.handle());
        }
    }
    let reached: HashSet<ModelRef> = privacy.reached.keys().copied().collect();
    for cycle in cycles(reg.models().len(), &edges, &reached, &mut steps) {
        report(reg, &edges, &cycle, findings);
    }
    privacy
}

/// Every resolved `ref` field of the registry as an edge, in model then field order.
fn edges(reg: &Registry) -> Vec<Edge> {
    // `(model, field)` of every ref that is the inverse of a `children` field pointing at it.
    let mut inverses: HashSet<(ModelRef, &str)> = HashSet::new();
    for model in reg.models() {
        for field in model.fields() {
            if let (FieldKind::Children { inverse, .. }, Some(child)) = (&field.kind, field.target)
            {
                inverses.insert((child, inverse.as_str()));
            }
        }
    }
    let mut edges = Vec::new();
    for model in reg.models() {
        for field in model.fields() {
            let (Some((fate, on_delete)), Some(to)) =
                (fate(field, model.handle(), &inverses), field.target)
            else {
                continue;
            };
            edges.push(Edge {
                from: model.handle(),
                field: field.name.clone(),
                to,
                fate,
                on_delete,
            });
        }
    }
    edges
}

/// The erasure of `person`: a breadth-first walk over the edges into each reached model. `steps`
/// counts the edges looked at and the models placed, so a test can prove the work linear.
fn walk(
    person: ModelRef,
    edges: &[Edge],
    into: &HashMap<ModelRef, Vec<usize>>,
    steps: &mut u64,
) -> Erasure {
    let mut depth: HashMap<ModelRef, usize> = HashMap::from([(person, 0)]);
    let mut reached = vec![person];
    let mut via = vec![None];
    let mut queue = VecDeque::from([person]);
    let mut walked = Vec::new();
    while let Some(to) = queue.pop_front() {
        let next = depth.get(&to).map_or(1, |d| d + 1);
        for edge in into
            .get(&to)
            .into_iter()
            .flatten()
            .filter_map(|&i| edges.get(i))
        {
            *steps += 1;
            walked.push(edge.clone());
            if edge.reaches() && !depth.contains_key(&edge.from) {
                depth.insert(edge.from, next);
                reached.push(edge.from);
                via.push(Some(walked.len() - 1));
                queue.push_back(edge.from);
            }
        }
    }
    let delete_order = delete_order(&reached, &walked, &depth, steps);
    Erasure {
        person,
        edges: walked,
        reached,
        via,
        delete_order,
    }
}

/// `reached` ordered so a model comes before every model it has a delete or follow edge to; among the
/// models free to go, the deepest first, then walk order. A cycle (only of cascades in a loaded
/// registry: `ZN-E265` refuses any other, and every edge from a model to itself is the database's or
/// refused) cannot be ordered inside, so each strongly connected group of the delete and follow edges
/// is one node of Kahn's algorithm: the cycle's models sit together, in (depth, walk) order, and every
/// other model keeps its place, so a model a cycle's member deletes with still waits for the whole
/// group. Tarjan's components, then Kahn over a heap keyed (depth, walk index) of each group's first
/// member: O((M + E) log M).
fn delete_order(
    reached: &[ModelRef],
    edges: &[Edge],
    depth: &HashMap<ModelRef, usize>,
    steps: &mut u64,
) -> Vec<ModelRef> {
    let at: HashMap<ModelRef, usize> = reached.iter().enumerate().map(|(i, &m)| (m, i)).collect();
    // `out[i]`: (walk index, edge index) of every model that model `i` is deleted with.
    let mut out: Vec<Vec<(usize, usize)>> = vec![Vec::new(); reached.len()];
    for (k, edge) in edges.iter().enumerate().filter(|(_, e)| e.deletes()) {
        *steps += 1;
        let (Some(&from), Some(&to)) = (at.get(&edge.from), at.get(&edge.to)) else {
            continue;
        };
        if let Some(list) = out.get_mut(from) {
            list.push((to, k));
        }
    }
    let key = |i: usize| {
        let d = reached
            .get(i)
            .and_then(|m| depth.get(m))
            .copied()
            .unwrap_or(0);
        (d, Reverse(i))
    };
    // Each group's members in the order they are placed, the first one keying the group.
    let mut groups = components(&out, steps);
    let mut group_of = vec![0; reached.len()];
    for (g, members) in groups.iter_mut().enumerate() {
        members.sort_unstable_by_key(|&i| Reverse(key(i)));
        for &m in members.iter() {
            if let Some(slot) = group_of.get_mut(m) {
                *slot = g;
            }
        }
    }
    // `next[g]`: the groups group `g` is deleted with; `waiting[g]`: how many edges it still waits for.
    let mut next: Vec<Vec<usize>> = vec![Vec::new(); groups.len()];
    let mut waiting: Vec<usize> = vec![0; groups.len()];
    for (from, list) in out.iter().enumerate() {
        for &(to, _) in list {
            *steps += 1;
            let (Some(&gf), Some(&gt)) = (group_of.get(from), group_of.get(to)) else {
                continue;
            };
            if gf != gt
                && let (Some(list), Some(n)) = (next.get_mut(gf), waiting.get_mut(gt))
            {
                list.push(gt);
                *n += 1;
            }
        }
    }
    let group_key = |g: usize| {
        groups
            .get(g)
            .and_then(|members| members.first())
            .map_or((0, Reverse(usize::MAX)), |&i| key(i))
    };
    let mut free: BinaryHeap<((usize, Reverse<usize>), usize)> = waiting
        .iter()
        .enumerate()
        .filter(|(_, n)| **n == 0)
        .map(|(g, _)| (group_key(g), g))
        .collect();
    let mut order = Vec::with_capacity(reached.len());
    while let Some((_, g)) = free.pop() {
        for &i in groups.get(g).into_iter().flatten() {
            *steps += 1;
            if let Some(&model) = reached.get(i) {
                order.push(model);
            }
        }
        for &to in next.get(g).into_iter().flatten() {
            *steps += 1;
            if let Some(n) = waiting.get_mut(to) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    free.push((group_key(to), to));
                }
            }
        }
    }
    order
}

/// Every group of models (a strongly connected component of delete and follow edges into models some
/// erasure reaches) that holds a cycle through an edge that is no `cascade`, as the edge indexes of one
/// such cycle, in the order they run: the erasure deletes along those edges itself, so it could not
/// order them, while a cycle of cascades alone is the database's to delete as one. Tarjan's algorithm
/// without recursion, then one breadth-first way back inside each group: O(M + E) for `models` models.
fn cycles(
    models: usize,
    edges: &[Edge],
    reached: &HashSet<ModelRef>,
    steps: &mut u64,
) -> Vec<Vec<usize>> {
    // `out[m]`: (target, edge index) of every live edge from model `m`.
    let mut out: Vec<Vec<(usize, usize)>> = vec![Vec::new(); models];
    for (i, e) in edges.iter().enumerate() {
        *steps += 1;
        if e.deletes()
            && reached.contains(&e.to)
            && let Some(list) = out.get_mut(e.from.0)
        {
            list.push((e.to.0, i));
        }
    }
    let groups = components(&out, steps);
    let mut group_of = vec![usize::MAX; models];
    for (g, members) in groups.iter().enumerate() {
        for &m in members {
            if let Some(slot) = group_of.get_mut(m) {
                *slot = g;
            }
        }
    }
    let mut found = Vec::new();
    for (g, members) in groups.iter().enumerate() {
        let inside = |m: usize| group_of.get(m) == Some(&g);
        // The group's first edge (in model then field order) that is no cascade, with both ends in
        // the group: with the group strongly connected, it closes a cycle. A group held together by
        // cascades alone is deleted by the database as one and is no cycle to refuse.
        let mut first: Option<(usize, usize, usize)> = None;
        for &m in members {
            for &(t, e) in out.get(m).into_iter().flatten() {
                *steps += 1;
                let free = edges
                    .get(e)
                    .is_some_and(|x| x.on_delete != OnDelete::Cascade);
                if free && inside(t) && first.is_none_or(|(_, _, f)| e < f) {
                    first = Some((m, t, e));
                }
            }
        }
        let Some((from, to, e)) = first else {
            continue;
        };
        // The way back from `to` to `from` inside the group, breadth first.
        let mut back: HashMap<usize, (usize, usize)> = HashMap::new();
        let mut queue = VecDeque::from([to]);
        let mut seen: HashSet<usize> = HashSet::from([to]);
        while let Some(at) = queue.pop_front() {
            if at == from {
                break;
            }
            for &(t, x) in out.get(at).into_iter().flatten() {
                *steps += 1;
                if inside(t) && seen.insert(t) {
                    back.insert(t, (at, x));
                    queue.push_back(t);
                }
            }
        }
        let mut path = Vec::new();
        let mut at = from;
        while at != to {
            let Some(&(prev, x)) = back.get(&at) else {
                break;
            };
            path.push(x);
            at = prev;
        }
        path.push(e);
        path.reverse();
        // `path` is now `e` then the way back, in the order the edges run.
        found.push(path);
    }
    found
}

/// The strongly connected components of the graph `out` (Tarjan's algorithm, with an explicit stack
/// so a chain of any length cannot overflow the call stack), in the order they complete.
fn components(out: &[Vec<(usize, usize)>], steps: &mut u64) -> Vec<Vec<usize>> {
    const NONE: usize = usize::MAX;
    let n = out.len();
    let mut index = vec![NONE; n];
    let mut low = vec![0; n];
    let mut on_stack = vec![false; n];
    let mut stack: Vec<usize> = Vec::new();
    let mut next = 0;
    let mut groups = Vec::new();
    for root in 0..n {
        if index.get(root) != Some(&NONE) {
            continue;
        }
        // Each frame: a model and how many of its edges were followed.
        let mut calls: Vec<(usize, usize)> = vec![(root, 0)];
        open(
            root,
            &mut next,
            &mut index,
            &mut low,
            &mut on_stack,
            &mut stack,
        );
        while let Some(&(v, k)) = calls.last() {
            *steps += 1;
            if let Some(&(w, _)) = out.get(v).and_then(|list| list.get(k)) {
                if let Some(frame) = calls.last_mut() {
                    frame.1 += 1;
                }
                if index.get(w) == Some(&NONE) {
                    open(
                        w,
                        &mut next,
                        &mut index,
                        &mut low,
                        &mut on_stack,
                        &mut stack,
                    );
                    calls.push((w, 0));
                } else if on_stack.get(w) == Some(&true) {
                    let iw = index.get(w).copied().unwrap_or(NONE);
                    if let Some(lv) = low.get_mut(v) {
                        *lv = (*lv).min(iw);
                    }
                }
                continue;
            }
            calls.pop();
            let lv = low.get(v).copied().unwrap_or(0);
            if let Some(&(u, _)) = calls.last()
                && let Some(lu) = low.get_mut(u)
            {
                *lu = (*lu).min(lv);
            }
            if index.get(v) == Some(&lv) {
                let mut group = Vec::new();
                while let Some(w) = stack.pop() {
                    if let Some(s) = on_stack.get_mut(w) {
                        *s = false;
                    }
                    group.push(w);
                    if w == v {
                        break;
                    }
                }
                groups.push(group);
            }
        }
    }
    groups
}

/// Give `v` the next index and put it on the component stack.
fn open(
    v: usize,
    next: &mut usize,
    index: &mut [usize],
    low: &mut [usize],
    on_stack: &mut [bool],
    stack: &mut Vec<usize>,
) {
    if let (Some(i), Some(l), Some(s)) = (index.get_mut(v), low.get_mut(v), on_stack.get_mut(v)) {
        *i = *next;
        *l = *next;
        *s = true;
    }
    *next += 1;
    stack.push(v);
}

/// `ZN-E265` at the cycle's first edge that is no cascade (in model then field order), the one a module
/// can answer, naming every edge of the cycle with its module and pointer.
fn report(reg: &Registry, edges: &[Edge], cycle: &[usize], findings: &mut Vec<Finding>) {
    let Some(first) = cycle
        .iter()
        .copied()
        .filter(|&i| {
            edges
                .get(i)
                .is_some_and(|e| e.on_delete != OnDelete::Cascade)
        })
        .min()
        .and_then(|i| edges.get(i))
    else {
        return;
    };
    let name = |m: ModelRef| reg.get(m).map_or("?", |m| m.id.as_str());
    let text: Vec<String> = cycle
        .iter()
        .filter_map(|&i| edges.get(i))
        .map(|e| {
            let at = reg
                .get(e.from)
                .and_then(|m| m.field(&e.field))
                .map_or_else(String::new, |f| {
                    format!(" ({} {})", f.origin.module, f.origin.pointer)
                });
            format!("{}.{}{at} -> {}", name(e.from), e.field, name(e.to))
        })
        .collect();
    let Some(field) = reg.get(first.from).and_then(|m| m.field(&first.field)) else {
        return;
    };
    let at = if field.subject.is_some() {
        format!("{}/subject", field.origin.pointer)
    } else {
        field.origin.pointer.clone()
    };
    let fix = "answer one reference of the cycle that is no cascade with subject \"anonymise\" or {\"retain\": \"<reason>\"}";
    findings.push(
        Finding::error(
            code::DELETE_CYCLE,
            &field.origin.module,
            at,
            format!(
                "an erasure would delete records in a cycle: {}",
                text.join(", ")
            ),
        )
        .fix(fix),
    );
}

// ── Lookups over the person graph | decisions 7.11 ──

impl Registry {
    /// The first erasure (in model order) that reaches `model`, and the edge that reached it there
    /// (`None` when `model` is that erasure's person model); `None` when no erasure reaches it.
    #[must_use]
    pub fn reached_by(&self, model: ModelRef) -> Option<(&Erasure, Option<&Edge>)> {
        let erasure = self
            .privacy
            .reached
            .get(&model)
            .and_then(|&i| self.privacy.erasures.get(i))?;
        Some((erasure, erasure.reached_through(model)))
    }
}

impl Model {
    /// The fields the analytics projection may hold (decisions 7.11 part 1): none unless the model
    /// declares `analytics`, and never a sensitive or a secret field, which would sit there in plain.
    pub fn analytics_fields(&self) -> impl Iterator<Item = &Field> {
        self.fields()
            .iter()
            .filter(|f| self.capabilities.analytics && !f.sensitive && !f.secret)
    }
}

// ── Fates of one model's references | docs/decisions.md 7.9 "Account administration" ──

impl Registry {
    /// What an erasure that reaches their targets does to the records of `model` through each of its
    /// resolved `ref` fields, in field order: the fate the person graph gives the same edge. O(M + E)
    /// for M models and E fields.
    #[must_use]
    pub fn erasure_fates<'a>(&'a self, model: &'a Model) -> Vec<(&'a Field, Fate)> {
        let mut inverses: HashSet<(ModelRef, &str)> = HashSet::new();
        for other in self.models() {
            for field in other.fields() {
                if let (FieldKind::Children { inverse, .. }, Some(child)) =
                    (&field.kind, field.target)
                    && child == model.handle()
                {
                    inverses.insert((child, inverse.as_str()));
                }
            }
        }
        model
            .fields()
            .iter()
            .filter_map(|f| fate(f, model.handle(), &inverses).map(|(fate, _)| (f, fate)))
            .collect()
    }
}

#[cfg(test)]
mod tests;
