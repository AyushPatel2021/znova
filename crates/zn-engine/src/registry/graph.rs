//! The module dependency graph: duplicate names, missing dependencies, bridges, install order, cycles.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::check::names::list;
use crate::check::{Finding, code};
use crate::manifest::Manifest;

/// The modules of an installation in install order (each after all of its dependencies), as indices into
/// the manifest slice, plus the bridges that stay inactive because a dependency is not installed.
pub(crate) struct Graph {
    pub order: Vec<usize>,
    pub inactive_bridges: Vec<String>,
}

pub(crate) fn resolve(manifests: &[Manifest], findings: &mut Vec<Finding>) -> Graph {
    let mut by_name: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, m) in manifests.iter().enumerate() {
        let name = m.module.name.as_str();
        if by_name.contains_key(name) {
            findings.push(
                Finding::error(
                    code::DUPLICATE_MODULE,
                    name,
                    "/module/name",
                    format!("module {name:?} is given more than once"),
                )
                .fix("keep one manifest per module name; rename or remove the other"),
            );
        } else {
            by_name.insert(name, i);
        }
    }

    let (active, waiting) = taking_part(manifests, &by_name);

    for (name, &i) in &by_name {
        depends_findings(&manifests[i], &by_name, &active, findings);
        if let Some(missing) = waiting.get(name) {
            findings.push(
                Finding::warning(
                    code::BRIDGE_INACTIVE,
                    name,
                    "/module/bridge",
                    format!(
                        "bridge {name:?} stays inactive until these modules are installed: {}",
                        list(missing)
                    ),
                )
                .fix(format!("install {} to activate it", list(missing))),
            );
        }
    }

    let order = topo_order(manifests, &by_name, &active, findings);
    Graph {
        order,
        inactive_bridges: waiting.into_keys().map(str::to_owned).collect(),
    }
}

fn depends_findings(
    m: &Manifest,
    by_name: &BTreeMap<&str, usize>,
    active: &BTreeSet<&str>,
    findings: &mut Vec<Finding>,
) {
    let name = m.module.name.as_str();
    let mut seen = BTreeSet::new();
    for (j, dep) in m.module.depends.iter().enumerate() {
        let at = format!("/module/depends/{j}");
        if dep == name {
            findings.push(
                Finding::error(
                    code::DEPENDS_ENTRY,
                    name,
                    at,
                    "a module cannot depend on itself",
                )
                .fix("remove this entry"),
            );
        } else if !seen.insert(dep.as_str()) {
            findings.push(
                Finding::error(
                    code::DEPENDS_ENTRY,
                    name,
                    at,
                    format!("{dep:?} is listed twice"),
                )
                .fix("remove the repeated entry"),
            );
        } else if !m.module.bridge && !active.contains(dep.as_str()) {
            let why = if by_name.contains_key(dep.as_str()) {
                format!("dependency {dep:?} is an inactive bridge")
            } else {
                format!("dependency {dep:?} is not installed")
            };
            findings.push(
                Finding::error(code::MISSING_DEPENDENCY, name, at, why).fix(format!(
                    "install {dep:?} or remove it; installed modules: {}",
                    list(active.iter().filter(|a| **a != name))
                )),
            );
        }
    }
}

/// Kahn's algorithm, ready modules taken by name so the order does not depend on input order. Modules
/// left over sit on or behind a cycle: each cycle is reported once, and they are appended by name so
/// the rest of the checks still see their models.
fn topo_order(
    manifests: &[Manifest],
    by_name: &BTreeMap<&str, usize>,
    active: &BTreeSet<&str>,
    findings: &mut Vec<Finding>,
) -> Vec<usize> {
    let deps = |name: &str| -> BTreeSet<&str> {
        manifests[by_name[name]]
            .module
            .depends
            .iter()
            .map(String::as_str)
            .filter(|d| *d != name && active.contains(d))
            .collect()
    };
    let mut waiting: HashMap<&str, BTreeSet<&str>> = active.iter().map(|n| (*n, deps(n))).collect();
    let mut ready: BTreeSet<&str> = waiting
        .iter()
        .filter(|(_, d)| d.is_empty())
        .map(|(n, _)| *n)
        .collect();
    let mut order = Vec::with_capacity(active.len());
    while let Some(next) = ready.pop_first() {
        waiting.remove(next);
        order.push(by_name[next]);
        for (name, d) in &mut waiting {
            if d.remove(next) && d.is_empty() {
                ready.insert(name);
            }
        }
    }
    if !waiting.is_empty() {
        report_cycles(manifests, by_name, &waiting, findings);
        let mut rest: Vec<&str> = waiting.keys().copied().collect();
        rest.sort_unstable();
        order.extend(rest.into_iter().map(|n| by_name[n]));
    }
    order
}

fn report_cycles(
    manifests: &[Manifest],
    by_name: &BTreeMap<&str, usize>,
    waiting: &HashMap<&str, BTreeSet<&str>>,
    findings: &mut Vec<Finding>,
) {
    let mut cycles: BTreeSet<Vec<&str>> = BTreeSet::new();
    let mut starts: Vec<&str> = waiting.keys().copied().collect();
    starts.sort_unstable();
    for start in starts {
        let mut path = vec![start];
        walk(start, waiting, &mut path, &mut cycles);
    }
    for cycle in cycles {
        let (Some(&first), Some(&second)) = (cycle.first(), cycle.get(1).or(cycle.first())) else {
            continue;
        };
        let m = &manifests[by_name[first]];
        let j = m
            .module
            .depends
            .iter()
            .position(|d| d == second)
            .unwrap_or(0);
        let mut shown = cycle.clone();
        shown.push(first);
        findings.push(
            Finding::error(
                code::DEPENDENCY_CYCLE,
                first,
                format!("/module/depends/{j}"),
                format!("dependency cycle: {}", shown.join(" -> ")),
            )
            .fix(
                "break the cycle: move the shared models into a lower module, or join the \
                 modules with a bridge that depends on both",
            ),
        );
    }
}

/// Depth-first search for cycles through `path`; each found cycle is rotated to start at its smallest
/// name so it is recorded once.
fn walk<'a>(
    at: &'a str,
    waiting: &HashMap<&'a str, BTreeSet<&'a str>>,
    path: &mut Vec<&'a str>,
    cycles: &mut BTreeSet<Vec<&'a str>>,
) {
    let Some(next) = waiting.get(at) else {
        return;
    };
    for &dep in next {
        if let Some(pos) = path.iter().position(|p| *p == dep) {
            let mut cycle = path[pos..].to_vec();
            if let Some(min) = cycle
                .iter()
                .enumerate()
                .min_by_key(|(_, n)| **n)
                .map(|(i, _)| i)
            {
                cycle.rotate_left(min);
            }
            cycles.insert(cycle);
        } else if path.first().is_some_and(|s| *s < dep) {
            // Only extend through names above the start: every cycle is found from its smallest member.
            path.push(dep);
            walk(dep, waiting, path, cycles);
            path.pop();
        }
    }
}

/// The modules to install for `selected`: the selection, every module it depends on, and every
/// bridge whose dependencies are all in the set (repeated until no bridge is added).
#[must_use]
pub fn install_set(available: &[Manifest], selected: &[&str]) -> BTreeSet<String> {
    let by_name: HashMap<&str, &Manifest> = available
        .iter()
        .map(|m| (m.module.name.as_str(), m))
        .collect();
    let mut set = BTreeSet::new();
    let mut todo: Vec<&str> = selected.to_vec();
    while let Some(name) = todo.pop() {
        if let Some(m) = by_name.get(name)
            && set.insert(name.to_owned())
        {
            todo.extend(m.module.depends.iter().map(String::as_str));
        }
    }
    loop {
        let ready: Vec<String> = available
            .iter()
            .filter(|m| m.module.bridge && !set.contains(&m.module.name))
            .filter(|m| m.module.depends.iter().all(|d| set.contains(d)))
            .map(|m| m.module.name.clone())
            .collect();
        if ready.is_empty() {
            return set;
        }
        set.extend(ready);
    }
}

// ── Which modules take part: one answer for everyone who asks | #1083 ──

/// The modules of an installation that take part, and the bridges that wait.
#[derive(Debug, Clone, PartialEq)]
pub struct Active<'a> {
    /// In install order, each after everything it depends on. Of two manifests with one name, the
    /// first; a module on or behind a dependency cycle comes last (the registry refuses both).
    pub modules: Vec<&'a Manifest>,
    /// By name.
    pub waiting: Vec<Waiting<'a>>,
}

/// A bridge that waits: a module it depends on is not installed, or is a bridge that waits itself.
#[derive(Debug, Clone, PartialEq)]
pub struct Waiting<'a> {
    pub manifest: &'a Manifest,
    /// The modules it waits for, in the order of its `depends`; never empty.
    pub missing: Vec<&'a str>,
}

/// Which of `manifests` take part, as [`super::Registry::load`] resolves them. Any module that is
/// not a bridge takes part: a dependency it misses is the registry's finding, not a reason to wait.
#[must_use]
pub fn active(manifests: &[Manifest]) -> Active<'_> {
    let mut by_name: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, m) in manifests.iter().enumerate() {
        by_name.entry(m.module.name.as_str()).or_insert(i);
    }
    let (active, waiting) = taking_part(manifests, &by_name);
    // The findings are the registry's to report: only the order is asked here.
    let order = topo_order(manifests, &by_name, &active, &mut Vec::new());
    Active {
        modules: order.into_iter().map(|i| &manifests[i]).collect(),
        waiting: waiting
            .into_iter()
            .map(|(name, missing)| Waiting {
                manifest: &manifests[by_name[name]],
                missing,
            })
            .collect(),
    }
}

/// The names of `by_name` that take part, and for each bridge that does not, what it misses.
fn taking_part<'a>(
    manifests: &'a [Manifest],
    by_name: &BTreeMap<&'a str, usize>,
) -> (BTreeSet<&'a str>, BTreeMap<&'a str, Vec<&'a str>>) {
    let mut active: BTreeSet<&str> = by_name.keys().copied().collect();
    let mut waiting = BTreeMap::new();
    // A bridge that waits can strand another bridge built on it: repeat until nothing changes.
    loop {
        let stranded: Vec<&str> = active
            .iter()
            .copied()
            .filter(|name| {
                let m = &manifests[by_name[name]];
                m.module.bridge && missing(m, &active).next().is_some()
            })
            .collect();
        if stranded.is_empty() {
            break;
        }
        for name in stranded {
            active.remove(name);
            waiting.insert(name, Vec::new());
        }
    }
    // Asked once all are known: a bridge waits for every one of them, not only the first found.
    for (name, misses) in &mut waiting {
        misses.extend(missing(&manifests[by_name[name]], &active));
    }
    (active, waiting)
}

/// The modules `m` depends on that are not `active`, itself left out.
fn missing<'a>(m: &'a Manifest, active: &BTreeSet<&str>) -> impl Iterator<Item = &'a str> {
    let name = m.module.name.as_str();
    m.module
        .depends
        .iter()
        .map(String::as_str)
        .filter(move |d| *d != name && !active.contains(d))
}
