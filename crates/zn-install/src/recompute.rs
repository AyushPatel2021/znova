//! Recomputing stored computes after an install or upgrade (`docs/decisions.md` sections 2.2 and 5):
//! when a module's `logic.sha256` changed, every stored compute it declares; otherwise those that are
//! new or whose `function` or `depends` changed. One call per (model, declaring module, function) per
//! page; the result holds every stored field naming that function.
//!
//! A data migration: keyset pages in id order, one transaction per page that writes the changed values
//! and the step's cursor (`zn_module_step`) together, so a run that stopped resumes after the last page
//! that committed and a second run changes nothing (only values that differ are written). Computes
//! receive empty params, so a stored value never depends on who or when. Framework writes leave
//! `version`, `updated_at` and `updated_by` alone: no user changed the record.
//!
//! A new logic constraint does not check existing rows; it holds from the next write of each.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;

use serde_json::json;
use zn_engine::manifest::{Field, Manifest};
use zn_engine::registry::{Field as RegistryField, Model, Registry};
use zn_runtime::{
    Batch, Bytecode, Call, ColumnSpec, Expect, Limits, LogicEngine, LogicInstance, Output, QuickJs,
};
use zn_sql::query::{CmpOp, Col, Cond, Dir, OrderBy, Select, TableRef, Update, Value};
use zn_sql::{Db, Ident};

use zn_logic::{load, values};

use crate::error::InstallError;
use crate::record;

/// Stored computes of one (model, function) a module declares, recomputed together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub model: String,
    pub function: String,
    /// Field names, in declaration order.
    pub fields: Vec<String>,
    /// The union of their `depends`, sorted.
    pub depends: Vec<String>,
}

/// The stored computes `target` declares, keyed by (model id, field stable id), with their field.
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

/// The groups of `target` to recompute against the tenant's `before` record: all of them when the
/// logic changed or the module is new to the tenant, else those with a new or changed compute.
#[must_use]
pub fn groups(target: &Manifest, before: Option<&Manifest>, logic_changed: bool) -> Vec<Group> {
    let previous: BTreeMap<(String, u32), &Field> = before.map_or_else(BTreeMap::new, |b| {
        stored(b)
            .into_iter()
            .map(|(m, f)| ((m, f.stable_id), f))
            .collect()
    });
    let mut groups: BTreeMap<(String, String), (Group, bool)> = BTreeMap::new();
    for (model, field) in stored(target) {
        let Some(compute) = &field.compute else {
            continue;
        };
        let changed = logic_changed
            || before.is_none()
            || previous
                .get(&(model.clone(), field.stable_id))
                .is_none_or(|old| old.compute != field.compute);
        let entry = groups
            .entry((model.clone(), compute.function.clone()))
            .or_insert_with(|| {
                (
                    Group {
                        model: model.clone(),
                        function: compute.function.clone(),
                        fields: vec![],
                        depends: vec![],
                    },
                    false,
                )
            });
        entry.0.fields.push(field.name.clone());
        entry.0.depends.extend(compute.depends.iter().cloned());
        entry.1 |= changed;
    }
    groups
        .into_values()
        .filter(|(_, due)| *due)
        .map(|(mut g, _)| {
            g.depends.sort();
            g.depends.dedup();
            g
        })
        .collect()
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
    let found = tx
        .select(&q)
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
    pub module: &'a str,
    pub code: &'a Bytecode,
    /// The step key prefix: the SHA-256 of the whole target (every module and its manifest's SHA-256),
    /// so progress toward another target is never reused.
    pub target_sha256: &'a str,
    pub rows: NonZeroU32,
}

/// Recomputes `group` for the job's tenant; returns how many rows changed.
///
/// # Errors
/// `ZN-M080` database, `ZN-M081` logic, `ZN-M083` a value that does not fit, `ZN-M079` a group the
/// registry does not know.
pub(crate) async fn run(job: &Job<'_>, group: &Group) -> Result<u64, InstallError> {
    let Some(model) = job.registry.model(&group.model) else {
        return Err(InstallError::Record(format!(
            "{} is not installed",
            group.model
        )));
    };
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
        "recompute:{}:{}:{}",
        job.target_sha256, group.model, group.function
    );
    let begin = InstallError::db("opening a transaction");
    let tx = job.db.begin(job.tenant).await.map_err(begin)?;
    let mut cursor = record::cursor(&tx, job.module, &step).await?;
    tx.rollback()
        .await
        .map_err(InstallError::db("ending a read"))?;
    let mut written = 0;
    loop {
        let tx = job
            .db
            .begin(job.tenant)
            .await
            .map_err(InstallError::db("opening a transaction"))?;
        let page = page(&tx, model, &columns, cursor, job.rows).await?;
        let Some(&last) = page.ids.last() else {
            tx.rollback()
                .await
                .map_err(InstallError::db("ending a read"))?;
            break;
        };
        let batch = load::load(
            &tx,
            job.registry,
            model,
            &page.ids,
            &tree,
            false,
            &load::Trusted,
        )
        .await?;
        let result = compute(job, group, &specs, batch)?;
        let rows = changed(model, &fields, &specs, &result, &page)?;
        if !rows.is_empty() {
            written += rows.len() as u64;
            tx.update(&Update {
                tenant: job.tenant,
                from: TableRef {
                    table: model.table.clone(),
                    alias: ident("r")?,
                },
                columns: columns.clone(),
                rows,
                filter: Cond::True,
            })
            .await
            .map_err(InstallError::db(format!("writing {}", model.id)))?;
        }
        record::advance(&tx, job.module, &step, last).await?;
        tx.commit().await.map_err(InstallError::db(format!(
            "committing a page of {}",
            model.id
        )))?;
        cursor = last;
    }
    Ok(written)
}

/// Calls the group's function on one page, in a runtime built from the bundle for this call only.
fn compute(
    job: &Job<'_>,
    group: &Group,
    specs: &[ColumnSpec],
    batch: Batch,
) -> Result<Batch, InstallError> {
    let call = Call::new(&group.function, batch, Expect::Columns(specs.to_vec())).params(json!({}));
    let logic = |error| InstallError::Logic {
        module: job.module.to_owned(),
        function: group.function.clone(),
        error,
    };
    let mut instance = QuickJs
        .instantiate(job.code, &Limits::default())
        .map_err(logic)?;
    match instance.call(&call).map_err(logic)? {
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

/// The fields a group reads: every (model, field) its `depends` paths pass through.
fn reads(registry: &Registry, group: &Group) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    for path in &group.depends {
        let mut model = registry.model(&group.model);
        for part in path.split('.') {
            let Some(m) = model else { break };
            out.insert((m.id.clone(), part.to_owned()));
            model = m
                .field(part)
                .and_then(|f| f.target)
                .and_then(|t| registry.get(t));
        }
    }
    out
}

fn writes(group: &Group) -> BTreeSet<(String, String)> {
    group
        .fields
        .iter()
        .map(|f| (group.model.clone(), f.clone()))
        .collect()
}

/// The groups to recompute, in dependency order: the `due` ones, plus every stored compute of
/// `target` (any module) that reads a field a due group writes, transitively. A group runs after
/// every due group whose fields it reads; a cycle (which `zn check` should refuse) keeps manifest order.
#[must_use]
pub fn schedule(
    registry: &Registry,
    target: &[&Manifest],
    due: Vec<(String, Group)>,
) -> Vec<(String, Group)> {
    let initial = due.len();
    let mut all: Vec<(String, Group)> = due;
    for manifest in target {
        for group in groups(manifest, None, false) {
            let module = &manifest.module.name;
            if !all
                .iter()
                .any(|(m, g)| m == module && g.model == group.model && g.function == group.function)
            {
                all.push((module.clone(), group));
            }
        }
    }
    let reads: Vec<BTreeSet<(String, String)>> =
        all.iter().map(|(_, g)| reads(registry, g)).collect();
    let writes: Vec<BTreeSet<(String, String)>> = all.iter().map(|(_, g)| writes(g)).collect();
    // Does group `i` read what group `j` writes?
    let feeds = |j: usize, i: usize| j != i && !reads[i].is_disjoint(&writes[j]);
    let mut is_due: Vec<bool> = (0..all.len()).map(|i| i < initial).collect();
    loop {
        let grown: Vec<usize> = (0..all.len())
            .filter(|&i| !is_due[i] && (0..all.len()).any(|j| is_due[j] && feeds(j, i)))
            .collect();
        if grown.is_empty() {
            break;
        }
        for i in grown {
            is_due[i] = true;
        }
    }
    let mut placed = vec![false; all.len()];
    let mut order = Vec::new();
    while let Some(i) = (0..all.len()).find(|&i| {
        is_due[i] && !placed[i] && (0..all.len()).all(|j| placed[j] || !is_due[j] || !feeds(j, i))
    }) {
        placed[i] = true;
        order.push(i);
    }
    order.extend((0..all.len()).filter(|&i| is_due[i] && !placed[i]));
    let mut slots: Vec<Option<(String, Group)>> = all.into_iter().map(Some).collect();
    order
        .into_iter()
        .filter_map(|i| slots.get_mut(i).and_then(Option::take))
        .collect()
}

#[cfg(test)]
mod tests;
