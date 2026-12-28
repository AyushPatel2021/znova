//! What an outside write's logic loads read as gone while a delete job deletes (docs/decisions.md
//! 2.2, part 3b): the records of every job of the tenant past its point of no return
//! (`zn_sql::query::Jobs::Hiding`: `deleting`, `blocked`), and every row that goes with them. A
//! row goes with a job's records when a work row names it (a member or a root) or when one of its
//! `cascade` references points at one (an attached row); a link row goes when its source or its
//! target is one. The terms ride in the statements a load already sends ([`crate::Loader::hidden`]),
//! so they cost no statement, and behind one uncorrelated gate on the tenant's jobs, so with no job
//! in those states they cost that probe alone. The catalog knows the columns, so they are named
//! here and the renderer knows only the job tables (`zn_sql::query::Without`).

use zn_engine::manifest::{FieldKind, OnDelete};
use zn_engine::physical::{LINK_SOURCE, LINK_TARGET};
use zn_engine::registry::{Model, Registry};
use zn_sql::Ident;
use zn_sql::query::{CascadeTerm, Col, Cond, Jobs, Without};

use crate::error::LogicFault;

fn ident(model: &Model, s: &str) -> Result<Ident, LogicFault> {
    Ident::new(s).map_err(|e| LogicFault::Value {
        model: model.id.clone(),
        field: s.to_owned(),
        message: e.to_string(),
    })
}

fn at(alias: &Ident, column: &Ident) -> Col {
    Col {
        alias: alias.clone(),
        column: column.clone(),
    }
}

/// The `cascade` references of `model` as `(column, the target's table)`, in field order: the
/// columns that make a row of it go with the record they point at.
fn cascade_refs<'r>(registry: &'r Registry, model: &'r Model) -> Vec<(&'r Ident, &'r Ident)> {
    model
        .fields()
        .iter()
        .filter(|f| {
            matches!(
                f.kind,
                FieldKind::Ref {
                    on_delete: OnDelete::Cascade,
                    ..
                }
            )
        })
        .filter_map(|f| {
            let target = f.target.and_then(|t| registry.get(t))?;
            Some((f.column()?, &target.table))
        })
        .collect()
}

/// The row of `model` read as `alias` is not hidden: not a record of a hiding job, and none of its
/// `cascade` references nor `also` (a column with its target's table: the join column of the
/// relation the row is reached by, so a hidden parent has no children either) points at one.
///
/// # Errors
/// [`LogicFault::Value`] for an `id` column the query model cannot name (never for an installed
/// model).
pub(crate) fn hidden(
    registry: &Registry,
    model: &Model,
    alias: &Ident,
    also: Option<(&Ident, &Ident)>,
) -> Result<Cond, LogicFault> {
    let mut refs: Vec<(Col, Ident)> = cascade_refs(registry, model)
        .into_iter()
        .map(|(c, t)| (at(alias, c), t.clone()))
        .collect();
    if let Some((column, table)) = also
        && !refs.iter().any(|(c, t)| &c.column == column && t == table)
    {
        refs.push((at(alias, column), table.clone()));
    }
    let id = ident(model, "id")?;
    Ok(Cond::Cascade(Box::new(CascadeTerm::Without(Without {
        jobs: Jobs::Hiding,
        row: Some((model.table.clone(), at(alias, &id))),
        refs,
    }))))
}

/// The row of `model` read as `alias` is not attached to a record of a hiding job: none of its
/// `cascade` references points at one. `None` when the model has no such reference (nothing to
/// check). For a row whose own record is already checked another way (a link's target).
pub(crate) fn unattached(registry: &Registry, model: &Model, alias: &Ident) -> Option<Cond> {
    let refs: Vec<(Col, Ident)> = cascade_refs(registry, model)
        .into_iter()
        .map(|(c, t)| (at(alias, c), t.clone()))
        .collect();
    if refs.is_empty() {
        return None;
    }
    Some(Cond::Cascade(Box::new(CascadeTerm::Without(Without {
        jobs: Jobs::Hiding,
        row: None,
        refs,
    }))))
}

/// The link row read as `alias`, from a row of `source` to a row of `target`, is not hidden:
/// neither end is a record of a hiding job.
///
/// # Errors
/// [`LogicFault::Value`] for a link column the query model cannot name (never for an installed
/// model).
pub(crate) fn link(source: &Model, target: &Model, alias: &Ident) -> Result<Cond, LogicFault> {
    let refs = vec![
        (
            at(alias, &ident(source, LINK_SOURCE)?),
            source.table.clone(),
        ),
        (
            at(alias, &ident(source, LINK_TARGET)?),
            target.table.clone(),
        ),
    ];
    Ok(Cond::Cascade(Box::new(CascadeTerm::Without(Without {
        jobs: Jobs::Hiding,
        row: None,
        refs,
    }))))
}

#[cfg(test)]
mod tests;
