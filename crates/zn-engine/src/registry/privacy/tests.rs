//! The person graph's algorithms on hand-built edges: the delete order, the cycles of delete edges,
//! the precedence of fates, and a proof by counted steps that the work stays linear at scale.

use super::*;

fn edge(from: usize, to: usize, fate: Fate) -> Edge {
    Edge {
        from: ModelRef(from),
        field: format!("f{from}_{to}"),
        to: ModelRef(to),
        fate,
        on_delete: OnDelete::Restrict,
    }
}

fn refs(ids: &[usize]) -> Vec<ModelRef> {
    ids.iter().map(|&i| ModelRef(i)).collect()
}

fn into(edges: &[Edge]) -> HashMap<ModelRef, Vec<usize>> {
    let mut map: HashMap<ModelRef, Vec<usize>> = HashMap::new();
    for (i, e) in edges.iter().enumerate() {
        map.entry(e.to).or_default().push(i);
    }
    map
}

/// The cycles among the models every person in `people` reaches, as the cycles' edges' (from, to).
fn cycles_of(models: usize, edges: &[Edge], people: &[usize]) -> Vec<Vec<(usize, usize)>> {
    let into = into(edges);
    let mut steps = 0;
    let reached: HashSet<ModelRef> = people
        .iter()
        .flat_map(|&p| walk(ModelRef(p), edges, &into, &mut steps).reached)
        .collect();
    let mut found: Vec<Vec<(usize, usize)>> = cycles(models, edges, &reached, &mut steps)
        .into_iter()
        .map(|c| {
            c.iter()
                .filter_map(|&i| edges.get(i))
                .map(|e| (e.from.0, e.to.0))
                .collect()
        })
        .collect();
    found.sort();
    found
}

#[test]
fn deletes_run_deepest_first_and_a_cycle_sits_together() {
    let reached = refs(&[0, 1, 2]);
    let depth = HashMap::from([(ModelRef(0), 0), (ModelRef(1), 1), (ModelRef(2), 1)]);
    let mut steps = 0;
    // 1 and 2 both refer to 0; 1 deletes with it, 2 is anonymised.
    let edges = [
        edge(1, 0, Fate::Delete),
        edge(2, 0, Fate::Anonymise),
        edge(0, 0, Fate::Retain(None)),
    ];
    assert_eq!(
        delete_order(&reached, &edges, &depth, &mut steps),
        refs(&[1, 2, 0])
    );
    // A cycle between 0 and 1 goes as one, the deeper 1 first; 1 keys the group before 2 by walk order.
    let edges = [edge(1, 0, Fate::Delete), edge(0, 1, Fate::Follow)];
    assert_eq!(
        delete_order(&reached, &edges, &depth, &mut steps),
        refs(&[1, 0, 2])
    );
    // An edge from a model to itself is never waited for.
    let edges = [edge(1, 1, Fate::Delete), edge(1, 0, Fate::Delete)];
    assert_eq!(
        delete_order(&reached, &edges, &depth, &mut steps),
        refs(&[1, 2, 0])
    );
    // An edge from a model the erasure does not reach is not waited for.
    let edges = [edge(1, 0, Fate::Delete), edge(9, 1, Fate::Delete)];
    assert_eq!(
        delete_order(&reached, &edges, &depth, &mut steps),
        refs(&[1, 2, 0])
    );
}

/// A cycle of cascades behind a model that deletes with the person: the person P waits for the whole
/// cycle, never only for the walk order. P <- O (restrict, answered delete), L cascades to O and O's
/// `parent_line` cascades to L. Before the fix the cycle was left at the end and P went first, which
/// the database refuses with 23503 (O still refers to P).
#[test]
fn a_cycle_of_cascades_goes_before_the_model_it_deletes_with() {
    let cascade = |from, to| Edge {
        on_delete: OnDelete::Cascade,
        ..edge(from, to, Fate::Follow)
    };
    // 0 = P, 1 = O, 2 = L, and 3 = a model kept apart (anonymised) to show it keeps its place.
    let edges = [
        edge(1, 0, Fate::Delete),
        edge(3, 0, Fate::Anonymise),
        cascade(2, 1),
        cascade(1, 2),
    ];
    let mut steps = 0;
    let erasure = walk(ModelRef(0), &edges, &into(&edges), &mut steps);
    assert_eq!(erasure.reached, refs(&[0, 1, 3, 2]));
    assert_eq!(erasure.delete_order, refs(&[2, 1, 3, 0]));
    // A chain behind the cycle: 4 deletes with L, so it goes before the cycle, which goes before P.
    let mut longer = edges.to_vec();
    longer.push(edge(4, 2, Fate::Delete));
    let erasure = walk(ModelRef(0), &longer, &into(&longer), &mut steps);
    assert_eq!(erasure.delete_order, refs(&[4, 2, 1, 3, 0]));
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

/// One record reached through edges of different fates: retain over anonymise over delete.
#[test]
fn retain_prevails_over_anonymise_over_delete() {
    let kept = Fate::Retain(Some("kept".to_owned()));
    let cases: [(&[Fate], Option<Fate>); 7] = [
        (&[], None),
        (&[Fate::Delete], Some(Fate::Delete)),
        (&[Fate::Follow, Fate::Delete], Some(Fate::Follow)),
        (&[Fate::Delete, Fate::Anonymise], Some(Fate::Anonymise)),
        (&[Fate::Anonymise, Fate::Follow], Some(Fate::Anonymise)),
        (
            &[Fate::Delete, Fate::Retain(None), Fate::Anonymise],
            Some(Fate::Retain(None)),
        ),
        (
            &[Fate::Anonymise, kept.clone(), Fate::Retain(None)],
            Some(kept.clone()),
        ),
    ];
    for (fates, want) in cases {
        assert_eq!(Fate::prevailing(fates).cloned(), want, "{fates:?}");
    }
}

#[test]
fn the_walk_records_the_edge_that_reached_each_model() {
    // 1 -> 0 (delete), 2 -> 1 (anonymise), 2 -> 0 (delete): 2 is reached first through 2 -> 0.
    let edges = [
        edge(1, 0, Fate::Delete),
        edge(2, 1, Fate::Anonymise),
        edge(2, 0, Fate::Delete),
    ];
    let mut steps = 0;
    let erasure = walk(ModelRef(0), &edges, &into(&edges), &mut steps);
    assert_eq!(erasure.reached, refs(&[0, 1, 2]));
    assert_eq!(erasure.reached_through(ModelRef(0)), None);
    assert_eq!(
        erasure.reached_through(ModelRef(2)).map(|e| (e.from, e.to)),
        Some((ModelRef(2), ModelRef(0)))
    );
    assert_eq!(erasure.reached_through(ModelRef(7)), None);
    // 1 and 2 both delete with 0, at the same depth: walk order.
    assert_eq!(erasure.delete_order, refs(&[1, 2, 0]));
}

#[test]
fn cycles_are_found_once_per_group_with_their_tail_left_out() {
    // A self edge.
    assert_eq!(
        cycles_of(1, &[edge(0, 0, Fate::Delete)], &[0]),
        vec![vec![(0, 0)]]
    );
    // Two models deleting each other, behind the person 0.
    let two = [
        edge(1, 0, Fate::Delete),
        edge(2, 1, Fate::Delete),
        edge(1, 2, Fate::Follow),
    ];
    assert_eq!(cycles_of(3, &two, &[0]), vec![vec![(2, 1), (1, 2)]]);
    // A cycle of three with a tail: 4 -> 3 -> 1 -> 2 -> 3 (cycle 1, 2, 3); the tail 4 is no part of it.
    let tail = [
        edge(1, 0, Fate::Delete),
        edge(2, 1, Fate::Delete),
        edge(3, 2, Fate::Delete),
        edge(1, 3, Fate::Delete),
        edge(4, 1, Fate::Delete),
    ];
    assert_eq!(
        cycles_of(5, &tail, &[0]),
        vec![vec![(2, 1), (1, 3), (3, 2)]]
    );
    // Two separate groups give one cycle each.
    let groups = [
        edge(1, 0, Fate::Delete),
        edge(2, 1, Fate::Delete),
        edge(1, 2, Fate::Delete),
        edge(3, 0, Fate::Delete),
        edge(3, 3, Fate::Follow),
    ];
    assert_eq!(
        cycles_of(4, &groups, &[0]),
        vec![vec![(2, 1), (1, 2)], vec![(3, 3)]]
    );
}

/// A cycle of cascades alone is the database's to delete as one; a cycle with one reference that is
/// no cascade is the erasure's, found from that reference.
#[test]
fn a_cycle_of_cascades_alone_is_no_cycle() {
    let cascade = |from, to| Edge {
        on_delete: OnDelete::Cascade,
        ..edge(from, to, Fate::Follow)
    };
    let alone = [
        edge(1, 0, Fate::Delete),
        cascade(2, 1),
        cascade(1, 2),
        cascade(2, 2),
    ];
    assert_eq!(cycles_of(3, &alone, &[0]), Vec::<Vec<_>>::new());
    let mixed = [
        edge(1, 0, Fate::Delete),
        cascade(1, 2),
        edge(2, 1, Fate::Delete),
    ];
    assert_eq!(cycles_of(3, &mixed, &[0]), vec![vec![(2, 1), (1, 2)]]);
}

#[test]
fn anonymise_and_retain_cycles_and_unreached_cycles_are_not_cycles() {
    // An anonymise edge closes the loop: each record is written once.
    let anonymise = [
        edge(1, 0, Fate::Delete),
        edge(2, 1, Fate::Delete),
        edge(1, 2, Fate::Anonymise),
    ];
    assert_eq!(cycles_of(3, &anonymise, &[0]), Vec::<Vec<_>>::new());
    // A retain edge never reaches its records.
    let retain = [edge(1, 0, Fate::Delete), edge(0, 1, Fate::Retain(None))];
    assert_eq!(cycles_of(2, &retain, &[0]), Vec::<Vec<_>>::new());
    // A delete cycle among models no erasure reaches is no erasure's business.
    let apart = [edge(2, 1, Fate::Delete), edge(1, 2, Fate::Delete)];
    assert_eq!(cycles_of(3, &apart, &[0]), Vec::<Vec<_>>::new());
}

/// Rule 18: the walk, the delete order and the cycle search stay linear in models and edges. Each
/// counts its steps (edges looked at, models placed, frames run); 10,000 models in a chain, in a fan
/// and in one long cycle stay within a small constant times M + E. The quadratic versions they
/// replace took about M squared over two, 50,000,000 steps here.
#[test]
fn the_graph_work_stays_linear_at_scale() {
    const M: usize = 10_000;
    let chain: Vec<Edge> = (1..M).map(|i| edge(i, i - 1, Fate::Delete)).collect();
    let fan: Vec<Edge> = (1..M).map(|i| edge(i, 0, Fate::Follow)).collect();
    let mut ring = chain.clone();
    ring.push(edge(0, M - 1, Fate::Delete));
    for (name, edges, cycles_found) in [("chain", &chain, 0), ("fan", &fan, 0), ("ring", &ring, 1)]
    {
        let mut steps = 0;
        let erasure = walk(ModelRef(0), edges, &into(edges), &mut steps);
        assert_eq!(erasure.reached.len(), M, "{name}");
        assert_eq!(erasure.delete_order.len(), M, "{name}");
        let reached: HashSet<ModelRef> = erasure.reached.iter().copied().collect();
        let found = cycles(M, edges, &reached, &mut steps);
        assert_eq!(found.len(), cycles_found, "{name}");
        let bound = 12 * u64::try_from(M + edges.len()).unwrap_or(u64::MAX);
        assert!(
            steps <= bound,
            "{name}: {steps} steps for {M} models, over {bound}"
        );
    }
    // The chain deletes from its far end; the fan's leaves go before the person, in walk order.
    let mut steps = 0;
    let erasure = walk(ModelRef(0), &chain, &into(&chain), &mut steps);
    assert_eq!(erasure.delete_order.first(), Some(&ModelRef(M - 1)));
    assert_eq!(erasure.delete_order.last(), Some(&ModelRef(0)));
    let erasure = walk(ModelRef(0), &fan, &into(&fan), &mut steps);
    assert_eq!(erasure.delete_order.first(), Some(&ModelRef(1)));
    assert_eq!(erasure.delete_order.last(), Some(&ModelRef(0)));
    // The ring is one cycle through every model, starting at its first edge's model.
    let reached: HashSet<ModelRef> = (0..M).map(ModelRef).collect();
    let found = cycles(M, &ring, &reached, &mut steps);
    assert_eq!(found.first().map(Vec::len), Some(M));
}
