//! Loads the batch a stored compute receives: the declared `depends` paths of a page of records, as
//! columns (`docs/decisions.md` section 2.1). A path through a relation (`lines.amount`,
//! `customer.credit_limit`) crosses as a nested batch whose child rows carry `id` plus the sub-paths:
//! `children` are the target rows whose inverse points at the parent, `ref_many` the link table's
//! targets, a `ref` its one target (none when null). Child rows are in id order per parent.
//!
//! Every read is one statement per model or link table per level, inside the caller's transaction,
//! which row-level security scopes to the tenant. It is a trusted framework read: no caller, no rules.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;

use zn_engine::encoding::system_encoding;
use zn_engine::manifest::FieldKind;
use zn_engine::physical::{LINK_SOURCE, LINK_TARGET};
use zn_engine::registry::{Model, Registry, Storage};
use zn_runtime::{Batch, Children, Column, Values};
use zn_sql::query::{Col, Cond, Dir, OrderBy, Select, TableRef, Value};
use zn_sql::{Ident, Tx};

use super::values;
use crate::error::InstallError;

/// Paths as a tree: each name with the sub-paths read through it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Tree(pub BTreeMap<String, Tree>);

impl Tree {
    pub(crate) fn of<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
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

type Loading<'a> = Pin<Box<dyn Future<Output = Result<Batch, InstallError>> + Send + 'a>>;

fn shape(model: &Model, field: &str, message: impl Into<String>) -> InstallError {
    InstallError::Value {
        model: model.id.clone(),
        field: field.to_owned(),
        message: message.into(),
    }
}

fn ident(model: &Model, s: &str) -> Result<Ident, InstallError> {
    Ident::new(s).map_err(|e| shape(model, s, e.to_string()))
}

fn ints(ids: &[i64]) -> Vec<Value> {
    ids.iter().map(|&i| Value::Int(i)).collect()
}

fn offset(model: &Model, field: &str, n: usize) -> Result<u32, InstallError> {
    u32::try_from(n).map_err(|_| shape(model, field, "too many related rows"))
}

/// Reads `columns` of the rows `ids` of `table`; rows by id.
async fn rows_by_id(
    tx: &Tx,
    model: &Model,
    table: &Ident,
    columns: &[Ident],
    ids: &[i64],
) -> Result<HashMap<i64, Vec<Option<Value>>>, InstallError> {
    let alias = ident(model, "r")?;
    let col = |c: &Ident| Col {
        alias: alias.clone(),
        column: c.clone(),
    };
    let id = ident(model, "id")?;
    let mut select_cols = vec![col(&id)];
    select_cols.extend(columns.iter().map(col));
    let q = Select {
        tenant: tx.tenant(),
        from: TableRef {
            table: table.clone(),
            alias: alias.clone(),
        },
        columns: select_cols,
        filter: Cond::In {
            col: col(&id),
            values: ints(ids),
            negated: false,
        },
        order: vec![],
        limit: None,
        offset: None,
    };
    let rows = tx
        .select(&q)
        .await
        .map_err(InstallError::db(format!("reading {}", model.id)))?;
    let mut out = HashMap::new();
    for mut row in rows {
        if let Some(Some(Value::Int(id))) = row.first().cloned() {
            row.remove(0);
            out.insert(id, row);
        }
    }
    Ok(out)
}

/// `(parent, child)` pairs of a relation read from `table`, ordered by child id.
async fn pairs(
    tx: &Tx,
    model: &Model,
    table: &Ident,
    parent: &Ident,
    child: &Ident,
    parents: &[i64],
) -> Result<Vec<(i64, i64)>, InstallError> {
    let alias = ident(model, "r")?;
    let col = |c: &Ident| Col {
        alias: alias.clone(),
        column: c.clone(),
    };
    let q = Select {
        tenant: tx.tenant(),
        from: TableRef {
            table: table.clone(),
            alias: alias.clone(),
        },
        columns: vec![col(parent), col(child)],
        filter: Cond::In {
            col: col(parent),
            values: ints(parents),
            negated: false,
        },
        order: vec![OrderBy {
            col: col(child),
            dir: Dir::Asc,
            nulls_first: false,
        }],
        limit: None,
        offset: None,
    };
    let rows = tx.select(&q).await.map_err(InstallError::db(format!(
        "reading the relations of {}",
        model.id
    )))?;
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
) -> Result<(Vec<u32>, Vec<i64>), InstallError> {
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

/// The batch of `tree` for the rows `ids` of `model`, in that order (an id may repeat); `with_id` puts
/// the ids in as `id` (nested batches always have it).
pub(crate) fn load<'a>(
    tx: &'a Tx,
    registry: &'a Registry,
    model: &'a Model,
    ids: &'a [i64],
    tree: &'a Tree,
    with_id: bool,
) -> Loading<'a> {
    Box::pin(async move {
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
        let mut unique = ids.to_vec();
        unique.sort_unstable();
        unique.dedup();
        let idents: Vec<Ident> = columns.iter().map(|(_, c)| c.clone()).collect();
        let rows = if idents.is_empty() {
            HashMap::new()
        } else {
            rows_by_id(tx, model, &model.table, &idents, &unique).await?
        };
        let value_of = |id: i64, name: &str| -> Option<Value> {
            let at = columns.iter().position(|(n, _)| n == name)?;
            rows.get(&id).and_then(|r| r.get(at).cloned().flatten())
        };
        let mut batch = Batch::new(ids.len());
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
                let column = values::column(values::encoding_of(kind, name), &vals)
                    .map_err(|m| shape(model, name, m))?;
                push(&mut batch, name, column)?;
                continue;
            }
            let Some(f) = field else {
                return Err(shape(model, name, "a system column has no sub-paths"));
            };
            let Some(target) = f.target.and_then(|t| registry.get(t)) else {
                return Err(shape(model, name, "the related model is not installed"));
            };
            let (offsets, child_ids) = match (&f.kind, &f.storage) {
                (FieldKind::Ref { .. }, _) => {
                    let mut offsets = vec![0];
                    let mut children = Vec::new();
                    for &id in ids {
                        if let Some(Value::Int(t)) = value_of(id, name) {
                            children.push(t);
                        }
                        offsets.push(offset(model, name, children.len())?);
                    }
                    (offsets, children)
                }
                (FieldKind::RefMany { .. }, Storage::Link(link)) => {
                    let (source, target_col) =
                        (ident(model, LINK_SOURCE)?, ident(model, LINK_TARGET)?);
                    let found = pairs(tx, model, link, &source, &target_col, &unique).await?;
                    group(model, name, ids, &found)?
                }
                (FieldKind::Children { inverse, .. }, _) => {
                    let Some(column) = target.field(inverse).and_then(|i| i.column()) else {
                        return Err(shape(model, name, "the inverse reference has no column"));
                    };
                    let id = ident(model, "id")?;
                    let found = pairs(tx, target, &target.table, column, &id, &unique).await?;
                    group(model, name, ids, &found)?
                }
                _ => return Err(shape(model, name, "only relations have sub-paths")),
            };
            let child = load(tx, registry, target, &child_ids, sub, true).await?;
            let children =
                Children::new(offsets, child).map_err(|e| shape(model, name, e.message))?;
            push(&mut batch, name, Column::new(Values::Children(children)))?;
        }
        Ok(batch)
    })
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
}
