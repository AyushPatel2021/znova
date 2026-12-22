//! The person graph (docs/decisions.md 7.11 parts 1 and 3): from each person model, the `ref` edges an
//! erasure walks, in the order it walks them, and the order its deletes run. Fixed at build, so an
//! erasure's plan is a walk of known edges. Built once per registry, linear in models and fields for each
//! person model (rule 18); a cycle of delete edges is refused here (`ZN-E265`).

use std::collections::{HashMap, HashSet, VecDeque};

use super::{Field, ModelRef, Registry};
use crate::check::{Finding, code};
use crate::manifest::{FieldKind, RetentionAction, Subject};

/// What an erasure does to the records found through one edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fate {
    /// Their personal fields are set to their erase values.
    Anonymise,
    /// They are deleted (anonymised under an anonymising request, or when a reference restricts it).
    Delete,
    /// They are kept unchanged: the module's reason, or `None` for an unanswered reference (from a
    /// model with no personal field, or to a model only reached from a person).
    Retain(Option<String>),
    /// The unanswered inverse of a `children` field of its target: the record goes as its parent does.
    Follow,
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
    /// The reached models in the order their deletes run: a model before every model it is deleted
    /// with (a delete or follow edge to it), so children go first and the person model, unless it
    /// refers to a reached model by a delete edge itself, last.
    pub delete_order: Vec<ModelRef>,
}

/// What the registry keeps of the person graph.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Privacy {
    /// One per person model, in model order.
    pub(super) erasures: Vec<Erasure>,
    /// Models an anonymisation can reach: every model an erasure reaches (a blocked delete is
    /// anonymised instead) and every model whose retention policy anonymises.
    pub(super) anonymisable: HashSet<ModelRef>,
}

/// The fate of a `ref` field of `from`, or `None` for a field that is not a resolved `ref`.
fn fate(field: &Field, from: ModelRef, inverses: &HashSet<(ModelRef, &str)>) -> Option<Fate> {
    if !matches!(field.kind, FieldKind::Ref { .. }) || field.target.is_none() {
        return None;
    }
    Some(match &field.subject {
        Some(Subject::Anonymise) => Fate::Anonymise,
        Some(Subject::Delete) => Fate::Delete,
        Some(Subject::Retain(reason)) => Fate::Retain(Some(reason.clone())),
        None if inverses.contains(&(from, field.name.as_str())) => Fate::Follow,
        None => Fate::Retain(None),
    })
}

/// Build the person graph of `reg` and report every cycle of delete edges.
pub(super) fn build(reg: &Registry, findings: &mut Vec<Finding>) -> Privacy {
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
    let mut edges: Vec<Edge> = Vec::new();
    let mut into: HashMap<ModelRef, Vec<usize>> = HashMap::new();
    for model in reg.models() {
        for field in model.fields() {
            let (Some(fate), Some(to)) = (fate(field, model.handle(), &inverses), field.target)
            else {
                continue;
            };
            into.entry(to).or_default().push(edges.len());
            edges.push(Edge {
                from: model.handle(),
                field: field.name.clone(),
                to,
                fate,
            });
        }
    }
    let mut privacy = Privacy::default();
    for model in reg.models().iter().filter(|m| m.person) {
        let erasure = walk(model.handle(), &edges, &into);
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
    cycles(reg, &edges, &privacy, findings);
    privacy
}

/// The erasure of `person`: a breadth-first walk over the edges into each reached model.
fn walk(person: ModelRef, edges: &[Edge], into: &HashMap<ModelRef, Vec<usize>>) -> Erasure {
    let mut depth: HashMap<ModelRef, usize> = HashMap::from([(person, 0)]);
    let mut reached = vec![person];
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
            walked.push(edge.clone());
            if edge.reaches() && !depth.contains_key(&edge.from) {
                depth.insert(edge.from, next);
                reached.push(edge.from);
                queue.push_back(edge.from);
            }
        }
    }
    let delete_order = delete_order(&reached, &walked, &depth);
    Erasure {
        person,
        edges: walked,
        reached,
        delete_order,
    }
}

/// `reached` ordered so a model comes before every model it has a delete or follow edge to; among the
/// models free to go, the deepest first, then walk order. A cycle (refused by `ZN-E265`, so never in a
/// loaded registry) leaves its models in walk order at the end.
fn delete_order(
    reached: &[ModelRef],
    edges: &[Edge],
    depth: &HashMap<ModelRef, usize>,
) -> Vec<ModelRef> {
    let mut waiting: HashMap<ModelRef, usize> = HashMap::new();
    for edge in edges.iter().filter(|e| e.deletes() && e.from != e.to) {
        *waiting.entry(edge.to).or_default() += 1;
    }
    let mut order = Vec::with_capacity(reached.len());
    let mut placed: HashSet<ModelRef> = HashSet::new();
    loop {
        let free = reached
            .iter()
            .enumerate()
            .filter(|(_, m)| !placed.contains(m) && waiting.get(m).is_none_or(|n| *n == 0))
            .max_by_key(|(i, m)| (depth.get(m).copied().unwrap_or(0), usize::MAX - i));
        let Some((_, &model)) = free else {
            break;
        };
        placed.insert(model);
        order.push(model);
        for edge in edges
            .iter()
            .filter(|e| e.deletes() && e.from == model && e.to != model)
        {
            if let Some(n) = waiting.get_mut(&edge.to) {
                *n = n.saturating_sub(1);
            }
        }
    }
    order.extend(reached.iter().filter(|m| !placed.contains(m)));
    order
}

/// Every cycle of delete and follow edges among the models some erasure reaches, reported once at its
/// first edge (`ZN-E265`): an erasure could not order its deletes.
fn cycles(reg: &Registry, edges: &[Edge], privacy: &Privacy, findings: &mut Vec<Finding>) {
    let reached: HashSet<ModelRef> = privacy
        .erasures
        .iter()
        .flat_map(|e| e.reached.iter().copied())
        .collect();
    let live: Vec<usize> = (0..edges.len())
        .filter(|&i| {
            edges
                .get(i)
                .is_some_and(|e| e.deletes() && reached.contains(&e.to))
        })
        .collect();
    // Peel off every model no remaining delete edge points at; what is left sits on or behind a cycle.
    let mut left: HashSet<ModelRef> = reached;
    loop {
        let pointed: HashSet<ModelRef> = live
            .iter()
            .filter_map(|&i| edges.get(i))
            .filter(|e| left.contains(&e.from))
            .map(|e| e.to)
            .collect();
        let before = left.len();
        left.retain(|m| pointed.contains(m));
        if left.len() == before {
            break;
        }
    }
    let mut done: HashSet<ModelRef> = HashSet::new();
    let mut starts: Vec<ModelRef> = left.iter().copied().collect();
    starts.sort();
    for start in starts {
        // Walk back along remaining edges until a model repeats (a cycle) or a known one is met.
        let mut path: Vec<(ModelRef, usize)> = Vec::new();
        let mut at = start;
        while !done.contains(&at) {
            if let Some(pos) = path.iter().position(|(m, _)| *m == at) {
                let cycle: Vec<usize> = path[pos..].iter().map(|(_, e)| *e).collect();
                report(reg, edges, &cycle, findings);
                break;
            }
            let Some(&back) = live.iter().find(|&&i| {
                edges
                    .get(i)
                    .is_some_and(|e| e.to == at && left.contains(&e.from))
            }) else {
                break;
            };
            path.push((at, back));
            at = edges.get(back).map_or(at, |e| e.from);
        }
        done.extend(path.iter().map(|(m, _)| *m));
        done.insert(start);
    }
}

fn report(reg: &Registry, edges: &[Edge], cycle: &[usize], findings: &mut Vec<Finding>) {
    let Some(first) = cycle.iter().copied().min().and_then(|i| edges.get(i)) else {
        return;
    };
    let name = |m: ModelRef| reg.get(m).map_or("?", |m| m.id.as_str());
    let mut steps: Vec<&Edge> = cycle.iter().filter_map(|&i| edges.get(i)).collect();
    steps.reverse();
    let text: Vec<String> = steps
        .iter()
        .map(|e| format!("{}.{} -> {}", name(e.from), e.field, name(e.to)))
        .collect();
    let Some(field) = reg.get(first.from).and_then(|m| m.field(&first.field)) else {
        return;
    };
    let at = if field.subject.is_some() {
        format!("{}/subject", field.origin.pointer)
    } else {
        field.origin.pointer.clone()
    };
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
        .fix("answer one reference of the cycle with subject \"anonymise\" or {\"retain\": \"<reason>\"}"),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edge(from: usize, to: usize, fate: Fate) -> Edge {
        Edge {
            from: ModelRef(from),
            field: format!("f{from}"),
            to: ModelRef(to),
            fate,
        }
    }

    #[test]
    fn deletes_run_deepest_first_and_a_cycle_keeps_walk_order() {
        let reached = [ModelRef(0), ModelRef(1), ModelRef(2)];
        let depth = HashMap::from([(ModelRef(0), 0), (ModelRef(1), 1), (ModelRef(2), 1)]);
        // 1 and 2 both refer to 0; 1 deletes with it, 2 is anonymised.
        let edges = [
            edge(1, 0, Fate::Delete),
            edge(2, 0, Fate::Anonymise),
            edge(0, 0, Fate::Retain(None)),
        ];
        assert_eq!(
            delete_order(&reached, &edges, &depth),
            [ModelRef(1), ModelRef(2), ModelRef(0)]
        );
        // A cycle between 0 and 1 (refused by ZN-E265) leaves them in walk order after the free one.
        let edges = [edge(1, 0, Fate::Delete), edge(0, 1, Fate::Follow)];
        assert_eq!(
            delete_order(&reached, &edges, &depth),
            [ModelRef(2), ModelRef(0), ModelRef(1)]
        );
    }

    #[test]
    fn each_fate_says_whether_it_reaches_and_deletes() {
        let fates = [
            (Fate::Anonymise, true, false),
            (Fate::Delete, true, true),
            (Fate::Follow, true, true),
            (Fate::Retain(None), false, false),
            (Fate::Retain(Some("kept".to_owned())), false, false),
        ];
        for (fate, reaches, deletes) in fates {
            let e = edge(0, 1, fate.clone());
            assert_eq!((e.reaches(), e.deletes()), (reaches, deletes), "{fate:?}");
        }
    }
}
