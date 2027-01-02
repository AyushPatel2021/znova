//! Loads the batch a stored compute receives: the declared `depends` paths of a page of records, as
//! columns (`docs/decisions.md` section 2.1). A path through a relation (`lines.amount`,
//! `customer.credit_limit`) crosses as a nested batch whose child rows carry `id` plus the sub-paths:
//! `children` are the target rows whose inverse points at the parent, `ref_many` the link table's
//! targets, a `ref` its one target (none when null). Child rows are in id order per parent.
//!
//! Every read is one statement per model or link table per level, inside the caller's transaction,
//! which row-level security scopes to the tenant. Computes, function defaults and logic constraints
//! load as a trusted framework read ([`Trusted`]: no caller, no rules); actions load through the
//! caller's read scope ([`Visible`]), so a related row the caller cannot read is left out (a `ref` to
//! one reads as null). The scope rides in the relation's own statement (on the target table for
//! `children`, an `EXISTS` on the target for `ref_many`), so a hidden row never leaves Postgres; a
//! `ref` read through a scope sends one statement for the targets it names (at most one per row
//! already read) and keeps those the scope sees. [`Loader::new_rows`] builds the batch of rows not inserted yet from their
//! values.
//!
//! A load never holds more than the logic engine's input limit allows (`docs/decisions.md` section
//! 2.1 "Input budget"): every read streams under one [`ReadBudget`] of [`Loader::input_bytes`],
//! each row counted as it is decoded at the bytes it adds to the batch
//! ([`values::batch_bytes`], times the rows of the batch that repeat it), so a batch past the limit
//! is refused (`ZN-L612`, [`LogicFault::Budget`]) while it is read, at most one row past it; the
//! batch built is checked exactly at the end. Rows the caller cannot see are never read, so never
//! counted. The rows read hold the pool's answer memory until the load returns; memory refused is
//! `ZN-S335` (a [`LogicFault::Db`]), which can come before the limit.
//!
//! A load also says which of its rows read a required field without a value ([`Empty`]): only a loose
//! column holds one (docs/decisions.md 5 "A held bridge"). It decides nothing: what runs stored
//! computes and constraints leaves those rows out, actions and schedules take them as they are.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;

use zn_engine::compile::ROOT_ALIAS;
use zn_engine::encoding::{Encoding, system_encoding};
use zn_engine::manifest::FieldKind;
use zn_engine::physical::{LINK_SOURCE, LINK_TARGET};
use zn_engine::registry::{Model, Registry, Storage};
use zn_runtime::{Batch, Children, Column, Values};
use zn_sql::db::Cost;
use zn_sql::query::{Col, Cond, Dir, Exists, OrderBy, Select, TableRef, Value};
use zn_sql::{Ident, ReadBudget, Row, Tx};

use crate::error::LogicFault;
use crate::values;

/// Paths as a tree: each name with the sub-paths read through it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tree(pub BTreeMap<String, Tree>);

impl Tree {
    #[must_use]
    pub fn of<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        let mut root = Self::default();
        for path in paths {
            let mut node = &mut root;
            for part in path.split('.') {
                node = node.0.entry(part.to_owned()).or_default();
            }
        }
        root
    }
}

/// Which rows of a model a load may include.
pub trait Visible: Sync {
    /// The condition, on the alias [`ROOT_ALIAS`], a row of `model` must meet; `None` when no row of
    /// it is visible. [`Cond::True`] skips the check.
    fn rows(&self, model: &Model) -> Option<Cond>;
}

/// Every row: the trusted framework read of computes, function defaults and logic constraints.
#[derive(Debug, Clone, Copy, Default)]
pub struct Trusted;

impl Visible for Trusted {
    fn rows(&self, _model: &Model) -> Option<Cond> {
        Some(Cond::True)
    }
}

type Loading<'a> = Pin<Box<dyn Future<Output = Result<Judged, LogicFault>> + Send + 'a>>;

fn shape(model: &Model, field: &str, message: impl Into<String>) -> LogicFault {
    LogicFault::Value {
        model: model.id.clone(),
        field: field.to_owned(),
        message: message.into(),
    }
}

fn ident(model: &Model, s: &str) -> Result<Ident, LogicFault> {
    Ident::new(s).map_err(|e| shape(model, s, e.to_string()))
}

fn ints(ids: &[i64]) -> Vec<Value> {
    ids.iter().map(|&i| Value::Int(i)).collect()
}

fn offset(model: &Model, field: &str, n: usize) -> Result<u32, LogicFault> {
    u32::try_from(n).map_err(|_| shape(model, field, "too many related rows"))
}

/// Reads `columns` of the rows `ids` of `table` under `budget`, each row counted at `cost`; rows by
/// id. With `lock`, only the rows that also meet it (a condition on [`ROOT_ALIAS`]), locked until
/// the transaction ends, in id order. With `hide`, only the rows a hiding delete job leaves
/// ([`crate::hide::hidden`], in the same statement).
async fn rows_by_id(
    tx: &Tx,
    model: &Model,
    columns: &[Ident],
    ids: &[i64],
    (lock, hide): (Option<&Cond>, Option<&Registry>),
    (budget, cost): (&mut ReadBudget, Cost<'_>),
) -> Result<HashMap<i64, Vec<Option<Value>>>, LogicFault> {
    let table = &model.table;
    let alias = ident(model, if lock.is_some() { ROOT_ALIAS } else { "r" })?;
    let col = |c: &Ident| Col {
        alias: alias.clone(),
        column: c.clone(),
    };
    let id = ident(model, "id")?;
    let mut select_cols = vec![col(&id)];
    select_cols.extend(columns.iter().map(col));
    let of_ids = Cond::In {
        col: col(&id),
        values: ints(ids),
        negated: false,
    };
    let q = Select {
        tenant: tx.tenant(),
        from: TableRef {
            table: table.clone(),
            alias: alias.clone(),
        },
        columns: select_cols,
        filter: match (lock, hide) {
            (None, None) => of_ids,
            (lock, hide) => {
                let mut all = vec![of_ids];
                all.extend(lock.cloned());
                if let Some(registry) = hide {
                    all.push(crate::hide::hidden(registry, model, &alias, None)?);
                }
                Cond::And(all)
            }
        },
        // Locks are taken in id order, so two runs lock the records they share in the same order.
        order: match lock {
            Some(_) => vec![OrderBy {
                col: col(&id),
                dir: Dir::Asc,
                nulls_first: false,
            }],
            None => vec![],
        },
        limit: None,
        offset: None,
    };
    let read = match lock {
        Some(_) => tx.select_for_update_within(&q, budget, cost).await,
        None => tx.select_within(&q, budget, cost).await,
    };
    let rows = read
        .map_err(LogicFault::db(format!("reading {}", model.id)))?
        .ok_or_else(|| over(model, budget))?;
    let mut out = HashMap::new();
    for mut row in rows {
        if let Some(Some(Value::Int(id))) = row.first().cloned() {
            row.remove(0);
            out.insert(id, row);
        }
    }
    Ok(out)
}

/// `(parent, child)` pairs of a relation read `from` a table under `budget`, each counted at
/// `cost`, ordered by child id: the rows whose `parent` is one of `parents` and that meet `scope`
/// (the caller's read scope, in the same statement, so a row it cannot read never leaves
/// Postgres).
async fn pairs(
    tx: &Tx,
    model: &Model,
    from: TableRef,
    (parent, child): (Col, Col),
    (parents, scope): (&[i64], Cond),
    (budget, cost): (&mut ReadBudget, Cost<'_>),
) -> Result<Vec<(i64, i64)>, LogicFault> {
    let q = Select {
        tenant: tx.tenant(),
        from,
        columns: vec![parent.clone(), child.clone()],
        filter: Cond::And(vec![
            Cond::In {
                col: parent,
                values: ints(parents),
                negated: false,
            },
            scope,
        ]),
        order: vec![OrderBy {
            col: child,
            dir: Dir::Asc,
            nulls_first: false,
        }],
        limit: None,
        offset: None,
    };
    let rows = tx
        .select_within(&q, budget, cost)
        .await
        .map_err(LogicFault::db(format!(
            "reading the relations of {}",
            model.id
        )))?
        .ok_or_else(|| over(model, budget))?;
    Ok(rows
        .iter()
        .filter_map(|r| match r.as_slice() {
            [Some(Value::Int(p)), Some(Value::Int(c))] => Some((*p, *c)),
            _ => None,
        })
        .collect())
}

/// Offsets and child ids, children grouped per parent in the order of `parents`.
fn group(
    model: &Model,
    field: &str,
    parents: &[i64],
    pairs: &[(i64, i64)],
) -> Result<(Vec<u32>, Vec<i64>), LogicFault> {
    let mut by_parent: HashMap<i64, Vec<i64>> = HashMap::new();
    for &(p, c) in pairs {
        by_parent.entry(p).or_default().push(c);
    }
    let mut offsets = vec![0];
    let mut children = Vec::new();
    for p in parents {
        if let Some(c) = by_parent.get(p) {
            children.extend_from_slice(c);
        }
        offsets.push(offset(model, field, children.len())?);
    }
    Ok((offsets, children))
}

/// One relation of a load level: `name` of `model` to `target`, for the rows `ids` (`unique` the
/// same ids once each, `times` how often each repeats, `refs` the value of a `ref` per row).
struct Relation<'a> {
    model: &'a Model,
    target: &'a Model,
    name: &'a str,
    ids: &'a [i64],
    unique: &'a [i64],
    times: &'a Times,
    refs: &'a [Option<i64>],
}

/// The offsets per row and the related ids, in row order, that the load may see, counted in
/// `budget` (the offsets, and the related ids the nested batch holds as `id`). With `hide`, a
/// `children` or `ref_many` hop leaves out the rows a hiding delete job takes, in its own
/// statement ([`crate::hide`]); a `ref` hop is cut by its target's read ([`Loader::level`]).
async fn related(
    tx: &Tx,
    f: &zn_engine::registry::Field,
    r: &Relation<'_>,
    (visible, hide): (&dyn Visible, Option<&Registry>),
    budget: &mut ReadBudget,
) -> Result<(Vec<u32>, Vec<i64>), LogicFault> {
    let (model, name) = (r.model, r.name);
    // The scope rides in the pairs' own statement, so every pair read is one the batch holds:
    // counted as it arrives, once for every row of the batch that repeats its parent.
    let scope = visible.rows(r.target);
    let per_parent = |row: &Row| match row.first() {
        Some(Some(Value::Int(p))) => ID_BYTES.saturating_mul(r.times.of(*p)),
        _ => 0,
    };
    let col = |alias: &Ident, column: &Ident| Col {
        alias: alias.clone(),
        column: column.clone(),
    };
    let (offsets, children) = match (&f.kind, &f.storage) {
        (FieldKind::Ref { .. }, _) => {
            let targets: Vec<i64> = r.refs.iter().flatten().copied().collect();
            let seen = seen(tx, r.target, &targets, visible).await?;
            let mut offsets = vec![0];
            let mut children = Vec::new();
            for t in r.refs {
                if let Some(t) = t
                    && seen.as_ref().is_none_or(|s| s.contains(t))
                {
                    children.push(*t);
                }
                offsets.push(offset(model, name, children.len())?);
            }
            count(model, budget, bytes_of(children.len(), ID_BYTES))?;
            (offsets, children)
        }
        (FieldKind::RefMany { .. }, Storage::Link(link)) => {
            let found = match scope {
                // No row of the target is visible: no statement.
                None => Vec::new(),
                Some(scope) => {
                    let (at, root) = (ident(model, "r")?, ident(model, ROOT_ALIAS)?);
                    let source = col(&at, &ident(model, LINK_SOURCE)?);
                    let target = col(&at, &ident(model, LINK_TARGET)?);
                    // The link's target must meet the scope: an `EXISTS` on the target table.
                    let scope = link_scope((model, r.target), (&at, &root), scope, hide)?;
                    let from = TableRef {
                        table: link.clone(),
                        alias: at,
                    };
                    let read = (r.unique, scope);
                    pairs(
                        tx,
                        model,
                        from,
                        (source, target),
                        read,
                        (budget, &per_parent),
                    )
                    .await?
                }
            };
            group(model, name, r.ids, &found)?
        }
        (FieldKind::Children { inverse, .. }, _) => {
            let Some(column) = r.target.field(inverse).and_then(|i| i.column()) else {
                return Err(shape(model, name, "the inverse reference has no column"));
            };
            let found = match scope {
                None => Vec::new(),
                Some(scope) => {
                    // The scope is a condition on the target's own rows, read here as the root.
                    let root = ident(model, ROOT_ALIAS)?;
                    let from = TableRef {
                        table: r.target.table.clone(),
                        alias: root.clone(),
                    };
                    let cols = (col(&root, column), col(&root, &ident(model, "id")?));
                    let scope = children_scope((model, r.target), (&root, column), scope, hide)?;
                    let read = (r.unique, scope);
                    pairs(tx, r.target, from, cols, read, (budget, &per_parent)).await?
                }
            };
            group(model, name, r.ids, &found)?
        }
        _ => return Err(shape(model, name, "only relations have sub-paths")),
    };
    count(model, budget, bytes_of(offsets.len(), OFFSET_BYTES))?;
    Ok((offsets, children))
}

/// The root rows of a load, read: the ids in batch order, once each in id order and how often
/// each repeats, the own columns read and their values by id.
struct Root<'a> {
    ids: &'a [i64],
    unique: &'a [i64],
    times: &'a Times,
    columns: &'a [(String, Ident)],
    rows: &'a HashMap<i64, Vec<Option<Value>>>,
}

/// The batch of `tree` over the root rows read: own columns from them, relations loaded under
/// `budget`; with its rows that read a required field without a value, in order, each once.
async fn assemble(
    l: &Loader<'_>,
    budget: &mut ReadBudget,
    model: &Model,
    root: &Root<'_>,
    tree: &Tree,
    with_id: bool,
) -> Result<Judged, LogicFault> {
    let Root {
        ids,
        unique,
        times,
        columns,
        rows,
    } = *root;
    let value_of = |id: i64, name: &str| -> Option<Value> {
        let at = columns.iter().position(|(n, _)| n == name)?;
        rows.get(&id).and_then(|r| r.get(at).cloned().flatten())
    };
    let mut batch = Batch::new(ids.len());
    let mut empty = Vec::new();
    let push = |batch: &mut Batch, name: &str, column: Column| {
        batch
            .push(name, column)
            .map_err(|e| shape(model, name, e.message))
    };
    if with_id {
        push(&mut batch, "id", Column::new(Values::I64(ids.to_vec())))?;
    }
    for (name, sub) in &tree.0 {
        if with_id && name == "id" {
            // A path naming `id` itself: the ids are in already.
            continue;
        }
        let field = model.field(name);
        let kind = field.map(|f| &f.kind);
        let nested = !sub.0.is_empty()
            || matches!(
                kind,
                Some(FieldKind::RefMany { .. } | FieldKind::Children { .. })
            );
        if !nested {
            let vals: Vec<Option<Value>> = ids.iter().map(|&id| value_of(id, name)).collect();
            if field.is_some_and(|f| f.required && f.column().is_some()) {
                let held = vals.iter().map(Option::is_some);
                unfilled(&mut empty, (model, name), (ids, rows), held);
            }
            let column = values::column(values::encoding_of(kind, name), &vals)
                .map_err(|m| shape(model, name, m))?;
            push(&mut batch, name, column)?;
            continue;
        }
        let Some(f) = field else {
            return Err(shape(model, name, "a system column has no sub-paths"));
        };
        let Some(target) = f.target.and_then(|t| l.registry.get(t)) else {
            return Err(shape(model, name, "the related model is not installed"));
        };
        let refs: Vec<Option<i64>> = ids
            .iter()
            .map(|&id| match value_of(id, name) {
                Some(Value::Int(t)) => Some(t),
                _ => None,
            })
            .collect();
        // Judged on the column itself: one whose target a delete job takes is not without a value.
        if f.required && f.column().is_some() {
            let held = refs.iter().map(Option::is_some);
            unfilled(&mut empty, (model, name), (ids, rows), held);
        }
        let rel = Relation {
            model,
            target,
            name,
            ids,
            unique,
            times,
            refs: &refs,
        };
        let hide = l.hidden.then_some(l.registry);
        let (mut offsets, mut child_ids) =
            related(l.tx, f, &rel, (l.visible, hide), budget).await?;
        // While hiding, a `ref` to a row a hiding job takes reads as null: its target's read
        // (sent anyway when the sub-paths read an own column of it) leaves it out, and so does the
        // batch. With no own column there is no read to cut, and none is added: the hops below
        // are cut by their own statements.
        let read = match (&f.kind, hide) {
            (FieldKind::Ref { .. }, Some(_)) => {
                let rows = l.level_rows(budget, target, &child_ids, sub, true).await?;
                if let Some(rows) = &rows {
                    (offsets, child_ids) = kept(model, name, &offsets, &child_ids, rows)?;
                }
                rows
            }
            _ => None,
        };
        let (child, below) = l.level(budget, target, &child_ids, sub, true, read).await?;
        lift(&mut empty, below, &offsets);
        let children = Children::new(offsets, child).map_err(|e| shape(model, name, e.message))?;
        push(&mut batch, name, Column::new(Values::Children(children)))?;
    }
    Ok((batch, one_each(empty)))
}

/// The ids among `ids` of `model` rows `visible` lets the load see; `None` when it sees every row
/// (no statement).
async fn seen(
    tx: &Tx,
    model: &Model,
    ids: &[i64],
    visible: &dyn Visible,
) -> Result<Option<std::collections::HashSet<i64>>, LogicFault> {
    let Some(cond) = visible.rows(model) else {
        return Ok(Some(std::collections::HashSet::new()));
    };
    if cond == Cond::True {
        return Ok(None);
    }
    if ids.is_empty() {
        return Ok(Some(std::collections::HashSet::new()));
    }
    let alias = ident(model, ROOT_ALIAS)?;
    let id = Col {
        alias: alias.clone(),
        column: ident(model, "id")?,
    };
    let rows = tx
        .select(&Select {
            tenant: tx.tenant(),
            from: TableRef {
                table: model.table.clone(),
                alias,
            },
            columns: vec![id.clone()],
            filter: Cond::And(vec![
                cond,
                Cond::In {
                    col: id,
                    values: ints(ids),
                    negated: false,
                },
            ]),
            order: vec![],
            limit: None,
            offset: None,
        })
        .await
        .map_err(LogicFault::db(format!("reading {}", model.id)))?;
    Ok(Some(
        rows.iter()
            .filter_map(|r| match r.first() {
                Some(Some(Value::Int(i))) => Some(*i),
                _ => None,
            })
            .collect(),
    ))
}

/// A row about to be created: its column values by field name (absent: not given), and the targets of
/// its `ref_many` fields.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NewRow {
    pub values: BTreeMap<String, Option<Value>>,
    pub links: BTreeMap<String, Vec<i64>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_become_a_tree() {
        let tree = Tree::of(["quantity", "lines.amount", "lines.product.name", "lines"]);
        let names: Vec<&String> = tree.0.keys().collect();
        assert_eq!(names, ["lines", "quantity"]);
        let lines = &tree.0["lines"];
        assert_eq!(lines.0.keys().collect::<Vec<_>>(), ["amount", "product"]);
        assert!(tree.0["quantity"].0.is_empty());
        assert_eq!(lines.0["product"].0.keys().collect::<Vec<_>>(), ["name"]);
    }

    #[test]
    fn a_row_counts_its_plain_columns_once_for_every_batch_row_repeating_it() {
        let times = Times::of_ids(&[5, 7, 5, 9, 5]);
        assert_eq!((times.of(5), times.of(7), times.of(1)), (3, 1, 1));
        assert_eq!(times.0.len(), 1, "only repeats are kept");
        // id, a text read as a plain column, a ref read through (nested: not counted here), a date.
        let costs = [Some(Encoding::Text), None, Some(Encoding::Days)];
        let row = |id: i64| -> Row {
            vec![
                Some(Value::Int(id)),
                Some(Value::Text("abcd".into())),
                Some(Value::Int(3)),
                None,
            ]
        };
        assert_eq!(row_cost(&costs, &times, &row(7)), 20 + 4);
        assert_eq!(row_cost(&costs, &times, &row(5)), 3 * (20 + 4));
        assert_eq!(row_cost(&costs, &times, &vec![None]), 0, "no id: nothing");
        assert_eq!(bytes_of(3, ID_BYTES), 24);
        assert_eq!(bytes_of(usize::MAX, ID_BYTES), u64::MAX);
    }

    /// What a nested batch found goes to the row that holds it: a row without children is skipped,
    /// and so is the empty list before it.
    #[test]
    fn a_nested_finding_names_the_row_that_reads_it_once() {
        let at = |row: usize, id: i64| Empty {
            row,
            model: "shop:unit".into(),
            id,
            field: "code".into(),
        };
        // Four rows, with two, none, none and three children.
        let offsets = [0, 2, 2, 2, 5];
        let mut empty = vec![at(3, 1)];
        lift(&mut empty, vec![at(0, 20), at(1, 21), at(4, 24)], &offsets);
        assert_eq!(empty, [at(3, 1), at(0, 20), at(0, 21), at(3, 24)]);
        let once = one_each(empty);
        assert_eq!(
            once,
            [at(0, 20), at(3, 1)],
            "the first one met, in row order"
        );
        let left: Vec<&char> = others(&['a', 'b', 'c', 'd', 'e'], &once).collect();
        assert_eq!(left, [&'b', &'c', &'e']);
        assert_eq!(others(&[1, 2], &[]).count(), 2);
    }
}

// ── Locked loads: an action's batch under its `when` ──

/// What [`Loader::locked`] found.
#[derive(Debug)]
pub enum Locked {
    /// Every id met the condition; its rows are locked until the transaction ends. `empty` as
    /// [`Loader::judged`] says it.
    Loaded { batch: Batch, empty: Vec<Empty> },
    /// The ids (in id order) that no longer meet the condition (or are gone); nothing was loaded.
    Left(Vec<i64>),
}

/// The own columns `tree` reads of `model` (stored fields and system columns), by field name.
fn columns_of(model: &Model, tree: &Tree) -> Result<Vec<(String, Ident)>, LogicFault> {
    let mut columns: Vec<(String, Ident)> = Vec::new();
    for name in tree.0.keys() {
        match model.field(name) {
            Some(f) => {
                if let Storage::Column(c) = &f.storage {
                    columns.push((name.clone(), c.clone()));
                }
            }
            None if system_encoding(name).is_some() => {
                columns.push((name.clone(), ident(model, name)?));
            }
            None => return Err(shape(model, name, "no such field")),
        }
    }
    Ok(columns)
}

/// `ids` once each, in id order.
fn unique_ids(ids: &[i64]) -> Vec<i64> {
    let mut unique = ids.to_vec();
    unique.sort_unstable();
    unique.dedup();
    unique
}

// ── Loads within the input budget (RT-5) ──

/// Bytes an id takes in a batch (an `i64` of the `id` column).
const ID_BYTES: u64 = 8;
/// Bytes an offset of a nested column takes (a `u32`).
const OFFSET_BYTES: u64 = 4;

/// Where a load reads and how much it may hold: the transaction, the installed models, the rows
/// the load may include, and the logic engine's input limit, which every read of one load counts
/// against ([`crate::Runtime::input_bytes`]; `docs/decisions.md` section 2.1 "Input budget").
#[derive(Clone, Copy)]
pub struct Loader<'a> {
    pub tx: &'a Tx,
    pub registry: &'a Registry,
    pub visible: &'a dyn Visible,
    /// The largest batch a load may build ([`zn_runtime::Limits::input_bytes`]).
    pub input_bytes: u64,
    /// Whether the load reads the records of every delete job past its point of no return
    /// (`deleting`, `blocked`), and the rows that go with them, as gone ([`crate::hide`]): an
    /// outside write's computes and constraints, so they see the tree as the job's check pass did
    /// (docs/decisions.md 2.2, part 3b). Each term rides in a statement the load sends anyway: a
    /// level's read, a `children` or `ref_many` hop's; a `ref` to such a row reads as null when
    /// its target's read is sent. Never through [`Visible`]: a scope other than [`Cond::True`]
    /// sends a statement per `ref` hop even with no job. Off for the install and for action and
    /// schedule batches, which read what their caller reads.
    pub hidden: bool,
}

impl Loader<'_> {
    /// The batch of `tree` for the rows `ids` of `model`, in that order (an id may repeat);
    /// `with_id` puts the ids in as `id` (nested batches always have it).
    ///
    /// # Errors
    /// [`LogicFault::Budget`] (`ZN-L612`) when the batch would pass [`Loader::input_bytes`],
    /// found while it is read; a path the model cannot load, a value that does not cross, or a
    /// database error.
    pub async fn load(
        &self,
        model: &Model,
        ids: &[i64],
        tree: &Tree,
        with_id: bool,
    ) -> Result<Batch, LogicFault> {
        let (batch, _) = self.judged(model, ids, tree, with_id).await?;
        Ok(batch)
    }

    /// [`Loader::load`] with the rows that read a required field without a value, in order.
    ///
    /// # Errors
    /// As [`Loader::load`].
    pub async fn judged(
        &self,
        model: &Model,
        ids: &[i64],
        tree: &Tree,
        with_id: bool,
    ) -> Result<Judged, LogicFault> {
        let mut budget = self.budget();
        if with_id {
            count(model, &mut budget, bytes_of(ids.len(), ID_BYTES))?;
        }
        let batch = self
            .level(&mut budget, model, ids, tree, with_id, None)
            .await;
        self.fits(model, batch)
    }

    /// The batch of `tree` for the rows `ids` of `model` (with `id`), like [`Loader::load`], when
    /// every one of them still meets `when` (a condition on [`ROOT_ALIAS`]): the root rows are read
    /// with `when` and `FOR NO KEY UPDATE` in the same statement as their own columns, so a row
    /// another transaction is changing is waited for and then checked again, and none can change
    /// before this one commits. No statement more than [`Loader::load`] when the tree reads an own
    /// column of the model; one when it reads none.
    ///
    /// # Errors
    /// As [`Loader::load`].
    pub async fn locked(
        &self,
        model: &Model,
        ids: &[i64],
        tree: &Tree,
        when: &Cond,
    ) -> Result<Locked, LogicFault> {
        let mut budget = self.budget();
        count(model, &mut budget, bytes_of(ids.len(), ID_BYTES))?;
        let columns = columns_of(model, tree)?;
        let unique = unique_ids(ids);
        let times = Times::of_ids(ids);
        let idents: Vec<Ident> = columns.iter().map(|(_, c)| c.clone()).collect();
        let costs = costs(model, tree, &columns, true);
        let cost = |row: &Row| row_cost(&costs, &times, row);
        let rows = rows_by_id(
            self.tx,
            model,
            &idents,
            &unique,
            (Some(when), self.hidden.then_some(self.registry)),
            (&mut budget, &cost),
        )
        .await
        .map_err(|e| root_fault(model, e))?;
        let left: Vec<i64> = unique
            .iter()
            .copied()
            .filter(|id| !rows.contains_key(id))
            .collect();
        if !left.is_empty() {
            return Ok(Locked::Left(left));
        }
        let root = Root {
            ids,
            unique: &unique,
            times: &times,
            columns: &columns,
            rows: &rows,
        };
        let batch = assemble(self, &mut budget, model, &root, tree, true).await;
        let (batch, empty) = self.fits(model, batch)?;
        Ok(Locked::Loaded { batch, empty })
    }

    /// The batch of `tree` for rows not inserted yet: own columns from their values, a `ref` path
    /// through the row it names, a `ref_many` through the targets given, and `children` empty
    /// (nothing can point at a row before it exists). No `id` column. With the rows that read a
    /// required field of a record they name without a value; their own fields are judged by the write
    /// itself, which fills some of them only in its insert.
    ///
    /// # Errors
    /// As [`Loader::load`].
    pub async fn new_rows(
        &self,
        model: &Model,
        rows: &[NewRow],
        tree: &Tree,
    ) -> Result<Judged, LogicFault> {
        let mut budget = self.budget();
        let batch = self.new_batch(&mut budget, model, rows, tree).await;
        self.fits(model, batch)
    }

    fn budget(&self) -> ReadBudget {
        ReadBudget::new(self.input_bytes)
    }

    /// `batch` when it is within the input limit exactly as the engine measures it; a budget
    /// refusal from inside the load named after `model`, the model of the call.
    fn fits(
        &self,
        model: &Model,
        judged: Result<Judged, LogicFault>,
    ) -> Result<Judged, LogicFault> {
        let (batch, empty) = judged.map_err(|e| root_fault(model, e))?;
        let size = u64::try_from(batch.byte_size()).unwrap_or(u64::MAX);
        if size > self.input_bytes {
            return Err(LogicFault::Budget {
                model: model.id.clone(),
                limit: self.input_bytes,
                read: size,
            });
        }
        Ok((batch, empty))
    }

    /// One level of a load: [`Loader::load`] under the load's `budget`, its own columns from `read`
    /// when the caller read them already ([`Loader::level_rows`]).
    fn level<'b>(
        &'b self,
        budget: &'b mut ReadBudget,
        model: &'b Model,
        ids: &'b [i64],
        tree: &'b Tree,
        with_id: bool,
        read: Option<HashMap<i64, Vec<Option<Value>>>>,
    ) -> Loading<'b> {
        Box::pin(async move {
            let columns = columns_of(model, tree)?;
            let unique = unique_ids(ids);
            let times = Times::of_ids(ids);
            let rows = if let Some(rows) = read {
                rows
            } else {
                let own = (&columns[..], &unique[..], &times);
                self.own_rows(budget, model, own, tree, with_id)
                    .await?
                    .unwrap_or_default()
            };
            let root = Root {
                ids,
                unique: &unique,
                times: &times,
                columns: &columns,
                rows: &rows,
            };
            assemble(self, budget, model, &root, tree, with_id).await
        })
    }

    /// [`Loader::new_rows`] under the load's `budget`.
    async fn new_batch(
        &self,
        budget: &mut ReadBudget,
        model: &Model,
        rows: &[NewRow],
        tree: &Tree,
    ) -> Result<Judged, LogicFault> {
        let mut batch = Batch::new(rows.len());
        let mut empty = Vec::new();
        let push = |batch: &mut Batch, name: &str, column: Column| {
            batch
                .push(name, column)
                .map_err(|e| shape(model, name, e.message))
        };
        for (name, sub) in &tree.0 {
            let Some(f) = model.field(name) else {
                // System columns hold nothing before the insert.
                let encoding =
                    system_encoding(name).ok_or_else(|| shape(model, name, "no such field"))?;
                let column = values::column(encoding, &vec![None; rows.len()])
                    .map_err(|m| shape(model, name, m))?;
                push(&mut batch, name, column)?;
                continue;
            };
            let value = |row: &NewRow| row.values.get(name).cloned().flatten();
            let nested = !sub.0.is_empty()
                || matches!(
                    f.kind,
                    FieldKind::RefMany { .. } | FieldKind::Children { .. }
                );
            if !nested {
                let vals: Vec<Option<Value>> = rows.iter().map(value).collect();
                let column = values::column(values::encoding_of(Some(&f.kind), name), &vals)
                    .map_err(|m| shape(model, name, m))?;
                push(&mut batch, name, column)?;
                continue;
            }
            let Some(target) = f.target.and_then(|t| self.registry.get(t)) else {
                return Err(shape(model, name, "the related model is not installed"));
            };
            let mut offsets = vec![0];
            let mut child_ids = Vec::new();
            for row in rows {
                match &f.kind {
                    FieldKind::Ref { .. } => {
                        if let Some(Value::Int(t)) = value(row) {
                            child_ids.push(t);
                        }
                    }
                    FieldKind::RefMany { .. } => {
                        child_ids.extend(row.links.get(name).into_iter().flatten().copied());
                    }
                    _ => {}
                }
                offsets.push(offset(model, name, child_ids.len())?);
            }
            count(model, budget, bytes_of(offsets.len(), OFFSET_BYTES))?;
            count(model, budget, bytes_of(child_ids.len(), ID_BYTES))?;
            let (child, below) = self
                .level(budget, target, &child_ids, sub, true, None)
                .await?;
            lift(&mut empty, below, &offsets);
            let children =
                Children::new(offsets, child).map_err(|e| shape(model, name, e.message))?;
            push(&mut batch, name, Column::new(Values::Children(children)))?;
        }
        Ok((batch, one_each(empty)))
    }
}

/// How often each id of a batch's rows repeats (an id missing from it: once).
struct Times(HashMap<i64, u64>);

impl Times {
    /// The repeats of `ids`; only ids that repeat are kept.
    fn of_ids(ids: &[i64]) -> Self {
        let mut all: HashMap<i64, u64> = HashMap::new();
        for &id in ids {
            *all.entry(id).or_default() += 1;
        }
        all.retain(|_, n| *n > 1);
        Self(all)
    }

    fn of(&self, id: i64) -> u64 {
        self.0.get(&id).copied().unwrap_or(1)
    }
}

/// Per own column of a level, its encoding when the batch holds it as a plain column (`None`: a
/// `ref` read through, whose target is a nested batch, or the `id` the batch already holds).
fn costs(
    model: &Model,
    tree: &Tree,
    columns: &[(String, Ident)],
    with_id: bool,
) -> Vec<Option<Encoding>> {
    columns
        .iter()
        .map(|(name, _)| {
            let through = tree.0.get(name).is_some_and(|sub| !sub.0.is_empty());
            (!through && (!with_id || name != "id"))
                .then(|| values::encoding_of(model.field(name).map(|f| &f.kind), name))
        })
        .collect()
}

/// What a row read by [`rows_by_id`] (its id first) adds to the batch: its plain columns, once
/// for every row of the batch that repeats it.
fn row_cost(costs: &[Option<Encoding>], times: &Times, row: &Row) -> u64 {
    let Some(Some(Value::Int(id))) = row.first() else {
        return 0;
    };
    let own = row
        .iter()
        .skip(1)
        .zip(costs)
        .filter_map(|(v, e)| e.map(|e| values::batch_bytes(e, v.as_ref())))
        .fold(0u64, u64::saturating_add);
    own.saturating_mul(times.of(*id))
}

/// `n` items of `each` bytes.
fn bytes_of(n: usize, each: u64) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX).saturating_mul(each)
}

/// Counts `bytes` the load builds in `budget`.
///
/// # Errors
/// [`LogicFault::Budget`] when they take it past its limit.
fn count(model: &Model, budget: &mut ReadBudget, bytes: u64) -> Result<(), LogicFault> {
    if budget.add(bytes) {
        Ok(())
    } else {
        Err(over(model, budget))
    }
}

/// [`LogicFault::Budget`] for a load of `model` whose `budget` is past its limit.
fn over(model: &Model, budget: &ReadBudget) -> LogicFault {
    LogicFault::Budget {
        model: model.id.clone(),
        limit: budget.limit(),
        read: budget.spent(),
    }
}

/// A budget refusal found reading any model of a load, named after `model`, the model of the call.
fn root_fault(model: &Model, e: LogicFault) -> LogicFault {
    match e {
        LogicFault::Budget { limit, read, .. } => LogicFault::Budget {
            model: model.id.clone(),
            limit,
            read,
        },
        other => other,
    }
}

// ── Loads that read a hiding delete job's rows as gone | #833 step 4 ──

/// `conds` as one condition: [`Cond::True`] for none, the one itself, else all of them.
fn all_of(mut conds: Vec<Cond>) -> Cond {
    match conds.len() {
        0 => Cond::True,
        1 => conds.pop().unwrap_or(Cond::True),
        _ => Cond::And(conds),
    }
}

/// The filter of a `ref_many` hop's link rows (read as `at`) from rows of `model` to `target`:
/// the target must meet `scope`, the caller's read scope, through an `EXISTS` on the target table
/// (read as `root`); with `hide`, neither end may be a hiding job's record and the target not
/// attached to one. [`Cond::True`] when there is nothing to check.
fn link_scope(
    (model, target): (&Model, &Model),
    (at, root): (&Ident, &Ident),
    scope: Cond,
    hide: Option<&Registry>,
) -> Result<Cond, LogicFault> {
    let mut on_target = Vec::new();
    if scope != Cond::True {
        on_target.push(scope);
    }
    let mut all = Vec::new();
    if let Some(registry) = hide {
        all.push(crate::hide::link(model, target, at)?);
        on_target.extend(crate::hide::unattached(registry, target, root));
    }
    if !on_target.is_empty() {
        let id = |alias: &Ident, column: &str| -> Result<Col, LogicFault> {
            Ok(Col {
                alias: alias.clone(),
                column: ident(model, column)?,
            })
        };
        all.push(Cond::Exists(Box::new(Exists {
            from: TableRef {
                table: target.table.clone(),
                alias: root.clone(),
            },
            join: vec![(id(root, "id")?, id(at, LINK_TARGET)?)],
            filter: all_of(on_target),
        })));
    }
    Ok(all_of(all))
}

/// The filter of a `children` hop's rows of `target` (read as `root`) under `model`, whose
/// `column` points at the parent: `scope`, and with `hide` the hiding term, the parent's join
/// column named whatever its delete action, so a hiding job's record has no children either.
fn children_scope(
    (model, target): (&Model, &Model),
    (root, column): (&Ident, &Ident),
    scope: Cond,
    hide: Option<&Registry>,
) -> Result<Cond, LogicFault> {
    let Some(registry) = hide else {
        return Ok(scope);
    };
    let term = crate::hide::hidden(registry, target, root, Some((column, &model.table)))?;
    Ok(all_of(
        [scope, term]
            .into_iter()
            .filter(|c| *c != Cond::True)
            .collect(),
    ))
}

/// The offsets and related ids of a `ref` hop (`offsets`, `ids`) without the ids `rows` (its
/// target's read) did not return.
fn kept(
    model: &Model,
    field: &str,
    offsets: &[u32],
    ids: &[i64],
    rows: &HashMap<i64, Vec<Option<Value>>>,
) -> Result<(Vec<u32>, Vec<i64>), LogicFault> {
    let mut out_offsets = Vec::with_capacity(offsets.len());
    let mut out_ids = Vec::with_capacity(ids.len());
    out_offsets.push(0);
    for pair in offsets.windows(2) {
        let [from, to] = pair else { continue };
        let at = |n: u32| usize::try_from(n).unwrap_or(usize::MAX);
        let row = ids.get(at(*from)..at(*to)).unwrap_or_default();
        out_ids.extend(row.iter().copied().filter(|id| rows.contains_key(id)));
        out_offsets.push(offset(model, field, out_ids.len())?);
    }
    Ok((out_offsets, out_ids))
}

impl Loader<'_> {
    /// The own columns `tree` reads of the rows `ids` of `model`, read under `budget` (cut by the
    /// hiding term when [`Loader::hidden`]); `None` when it reads no own column (no statement).
    async fn level_rows(
        &self,
        budget: &mut ReadBudget,
        model: &Model,
        ids: &[i64],
        tree: &Tree,
        with_id: bool,
    ) -> Result<Option<HashMap<i64, Vec<Option<Value>>>>, LogicFault> {
        let columns = columns_of(model, tree)?;
        let unique = unique_ids(ids);
        let times = Times::of_ids(ids);
        self.own_rows(budget, model, (&columns, &unique, &times), tree, with_id)
            .await
    }

    /// [`Loader::level_rows`] with the level's own columns, its ids once each and their repeats.
    async fn own_rows(
        &self,
        budget: &mut ReadBudget,
        model: &Model,
        (columns, unique, times): (&[(String, Ident)], &[i64], &Times),
        tree: &Tree,
        with_id: bool,
    ) -> Result<Option<HashMap<i64, Vec<Option<Value>>>>, LogicFault> {
        let idents: Vec<Ident> = columns.iter().map(|(_, c)| c.clone()).collect();
        if idents.is_empty() {
            return Ok(None);
        }
        let costs = costs(model, tree, columns, with_id);
        let cost = |row: &Row| row_cost(&costs, times, row);
        let hide = self.hidden.then_some(self.registry);
        rows_by_id(
            self.tx,
            model,
            &idents,
            unique,
            (None, hide),
            (budget, &cost),
        )
        .await
        .map(Some)
    }
}

// ── Required fields without a value (docs/decisions.md 5 "A held bridge") | #1083 ──

/// A batch and its rows that read a required field without a value, in order, each once.
pub type Judged = (Batch, Vec<Empty>);

/// A row of a batch that reads a required field without a value: one of its own, or one of a record
/// it reads through a relation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Empty {
    /// The row of the batch.
    pub row: usize,
    /// The record without the value, the first one met when there are several.
    pub model: String,
    pub id: i64,
    /// The field.
    pub field: String,
}

/// Adds the rows of `ids` whose `field` of `model` is not `held`. A record that was not read (gone,
/// or taken by a hiding delete job) is none of them.
fn unfilled(
    empty: &mut Vec<Empty>,
    (model, field): (&Model, &str),
    (ids, rows): (&[i64], &HashMap<i64, Vec<Option<Value>>>),
    held: impl Iterator<Item = bool>,
) {
    for (row, (&id, held)) in ids.iter().zip(held).enumerate() {
        if !held && rows.contains_key(&id) {
            empty.push(Empty {
                row,
                model: model.id.clone(),
                id,
                field: field.to_owned(),
            });
        }
    }
}

/// Adds `below`, the findings of a nested batch, to the rows its `offsets` give its rows to.
fn lift(empty: &mut Vec<Empty>, below: Vec<Empty>, offsets: &[u32]) {
    empty.extend(below.into_iter().map(|found| {
        let upto = offsets.partition_point(|&o| usize::try_from(o).is_ok_and(|o| o <= found.row));
        Empty {
            row: upto.saturating_sub(1),
            ..found
        }
    }));
}

/// The first finding of each row, in row order.
fn one_each(mut empty: Vec<Empty>) -> Vec<Empty> {
    empty.sort_by_key(|e| e.row);
    empty.dedup_by_key(|e| e.row);
    empty
}

/// `items` without the ones at the rows of `empty`, which are in order.
pub(crate) fn others<'a, T>(items: &'a [T], empty: &'a [Empty]) -> impl Iterator<Item = &'a T> {
    let mut left = empty.iter().map(|e| e.row).peekable();
    items
        .iter()
        .enumerate()
        .filter(move |(row, _)| left.next_if_eq(row).is_none())
        .map(|(_, item)| item)
}
