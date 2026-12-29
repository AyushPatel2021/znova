//! What a delete job of one root model relies on (docs/decisions.md 2.2 "The delete job, part 1",
//! #833 step 5b): the tables it may delete from, every foreign key into them as this release's
//! planner names it, the walk edges, and one digest of both. Built from the registry the server
//! serves, never from zn-install (an edit there moves the tenants' sync key), at no statement.
//!
//! - The tables: the root model's, every model a chain of `cascade` references from it leads to,
//!   and the link tables of their `ref_many` fields (owned by one of them or pointing at one), whose
//!   rows go by the database's cascade.
//! - The keys: every foreign key into those tables, `"<name>:<confdeltype>"` sorted by bytes,
//!   named by `zn_engine::physical::object_name` as zn-schema names them: a `ref` field's key
//!   (`r`, `c` or `n` by its `on_delete`) and a link table's two keys (`c`).
//! - The walk edges: per model the walk reaches, in the order it reaches them, each `cascade`
//!   reference into it (the referring model's table and column), so a level's sources of model F
//!   find their children along each edge from F.
//! - The digest: SHA-256 of the walk edges and the keys, so a release whose walk or whose keys
//!   differ adopts the job (`zn_sql::cascade` `Tx::cascade_adopt`).
//!
//! Each build reads the registry once per model it reaches plus one pass over the fields for the
//! link tables: linear in models and fields, as rule 18 asks of registry work.

use std::collections::{BTreeSet, HashSet};

use zn_engine::manifest::{FieldKind, OnDelete};
use zn_engine::physical::{LINK_SOURCE, LINK_TARGET, ObjectKind, object_name};
use zn_engine::registry::{ModelRef, Registry, Storage};
use zn_logic::Plan;
use zn_sql::Ident;
use zn_sql::cascade::{EDGES_BYTES, Reach, WalkEdge};

/// One walk edge: the rows of `table` whose `column` points at a row of `from` go with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edge {
    pub from: Ident,
    pub table: Ident,
    pub column: Ident,
}

/// What a delete job of one root model relies on (see the module text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relied {
    /// The root model's table.
    pub root: Ident,
    /// The tables the job may delete from, sorted.
    pub tables: Vec<String>,
    /// Every foreign key into them, `"<name>:<confdeltype>"`, sorted by bytes.
    pub expected: Vec<String>,
    /// The walk edges, in the order the walk reaches their source models.
    pub walk: Vec<Edge>,
    /// SHA-256 of the walk edges and the keys.
    pub digest: [u8; EDGES_BYTES as usize],
}

impl Relied {
    /// The gate's input in the planner's `schema`.
    #[must_use]
    pub fn reach<'a>(&'a self, schema: &'a str) -> Reach<'a> {
        Reach {
            schema,
            tables: &self.tables,
            expected: &self.expected,
        }
    }

    /// The walk edges as the statements take them.
    #[must_use]
    pub fn edges(&self) -> Vec<WalkEdge<'_>> {
        self.walk
            .iter()
            .map(|e| WalkEdge {
                from: &e.from,
                table: &e.table,
                column: &e.column,
            })
            .collect()
    }
}

/// The delete action letter Postgres holds for `action` (`pg_constraint.confdeltype`).
fn letter(action: OnDelete) -> char {
    match action {
        OnDelete::Restrict => 'r',
        OnDelete::Cascade => 'c',
        OnDelete::SetNull => 'n',
    }
}

/// `"<name>:<letter>"` of the foreign key on `column` of `table`; `None` when the name cannot be an
/// identifier (never for an installed model: the planner made it).
fn key(table: &Ident, column: &str, action: char) -> Option<String> {
    object_name(table, column, ObjectKind::ForeignKey)
        .ok()
        .map(|name| format!("{}:{action}", name.as_str()))
}

/// What a delete of `root` relies on; `None` when `root` is not a model of `registry`.
#[must_use]
pub fn relied(registry: &Registry, plan: &Plan, root: ModelRef) -> Option<Relied> {
    let root_table = registry.get(root)?.table.clone();
    // The models the walk reaches, breadth first from the root, and the edges into each.
    let mut reached: Vec<ModelRef> = vec![root];
    let mut seen: HashSet<ModelRef> = HashSet::from([root]);
    let mut walk = Vec::new();
    let mut keys: BTreeSet<String> = BTreeSet::new();
    let mut i = 0;
    while let Some(&target) = reached.get(i) {
        i += 1;
        let target_table = registry.get(target)?.table.clone();
        for inc in plan.incoming(target) {
            keys.extend(key(&inc.table, inc.column.as_str(), letter(inc.on_delete)));
            if inc.on_delete != OnDelete::Cascade {
                continue;
            }
            walk.push(Edge {
                from: target_table.clone(),
                table: inc.table.clone(),
                column: inc.column.clone(),
            });
            if seen.insert(inc.from) {
                reached.push(inc.from);
            }
        }
    }
    let mut tables: BTreeSet<String> = reached
        .iter()
        .filter_map(|m| registry.get(*m))
        .map(|m| m.table.as_str().to_owned())
        .collect();
    // The link tables whose rows go with a reached row: one pass over every field.
    for model in registry.models() {
        let owner = seen.contains(&model.handle());
        for f in model.fields() {
            let (FieldKind::RefMany { .. }, Storage::Link(link)) = (&f.kind, &f.storage) else {
                continue;
            };
            let target = f.target.is_some_and(|t| seen.contains(&t));
            if !owner && !target {
                continue;
            }
            tables.insert(link.as_str().to_owned());
            if owner {
                keys.extend(key(link, LINK_SOURCE, 'c'));
            }
            if target {
                keys.extend(key(link, LINK_TARGET, 'c'));
            }
        }
    }
    let expected: Vec<String> = keys.into_iter().collect();
    let digest = digest(&walk, &expected);
    Some(Relied {
        root: root_table,
        tables: tables.into_iter().collect(),
        expected,
        walk,
        digest,
    })
}

/// What a delete of the model stored in `table` relies on; `None` when no model of `registry` is
/// stored there (a model a later release retired).
#[must_use]
pub fn relied_by_table(registry: &Registry, plan: &Plan, table: &str) -> Option<Relied> {
    let model = registry
        .models()
        .iter()
        .find(|m| m.table.as_str() == table)?;
    relied(registry, plan, model.handle())
}

/// SHA-256 of the walk edges (`from`, `table`, `column` each) and the keys, every part length
/// prefixed (`zn_auth::token::sha256_parts`), the two lists apart by their counts.
fn digest(walk: &[Edge], expected: &[String]) -> [u8; EDGES_BYTES as usize] {
    let counts =
        [walk.len(), expected.len()].map(|n| u64::try_from(n).unwrap_or(u64::MAX).to_be_bytes());
    let mut parts: Vec<&[u8]> = Vec::with_capacity(walk.len() * 3 + expected.len() + 2);
    parts.push(&counts[0]);
    for e in walk {
        parts.extend([&e.from, &e.table, &e.column].map(|s| s.as_str().as_bytes()));
    }
    parts.push(&counts[1]);
    parts.extend(expected.iter().map(String::as_bytes));
    zn_auth::token::sha256_parts(&parts)
}

#[cfg(test)]
mod tests;
