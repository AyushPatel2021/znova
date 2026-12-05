//! A read as one statement (CLAUDE.md rule 17): the selection becomes one `query::Read`, with every
//! `ref` joined under its target's read scope (an unreadable record comes back as `null`, its display
//! beside it otherwise), `ref_many` and `children` nested and capped at the read's `related_limit`
//! (at most [`super::RELATED_CAP`]), and the capped count beside the page. The answer becomes JSON
//! records plus two side tables (`docs/decisions.md` 7.1 "The HTTP record API"):
//!
//! - `refs`: `{"<model id>": {"<id>": <display>}}`, the display of every record a returned reference
//!   names; `null` for a model without a display field, so every referenced record is listed;
//! - `more`: `{"<field>": [<record id>, ...]}`, the records whose related list was cut at the cap.
//!
//! All the scopes in one statement come from one `Compiler`. The joins get their own aliases (`r1`,
//! `n1`, ...), names the compiler never gives an `Exists` table, so a scope rebased onto one cannot
//! capture another table's columns.

use std::collections::HashMap;

use serde_json::{Map, Value as Json};
use zn_engine::compile::{Access, Compiler, ROOT_ALIAS, Scope};
use zn_engine::manifest::FieldKind;
use zn_engine::physical::{LINK_SOURCE, LINK_TARGET};
use zn_engine::registry::{Field, Model, ModelRef, Operation, Registry, Storage};
use zn_sql::Ident;
use zn_sql::db::{Counted, Joined, NestedRows, ReadRows};
use zn_sql::query::{Col, Cond, Dir, Nested, OrderBy, Read, RefJoin, Select, TableRef, Value};

use super::fields::{Selection, row_id};
use super::values::to_json;
use super::{ident, sys};
use crate::caller::Caller;
use crate::error::ApiError;

/// What a read answers: the records and the side tables.
#[derive(Debug, Default, PartialEq)]
pub struct Found {
    pub records: Vec<Json>,
    pub refs: Map<String, Json>,
    pub more: Map<String, Json>,
    pub count: Option<Counted>,
}

/// The model a join reads.
#[derive(Debug, Clone, Copy)]
struct Target<'a> {
    model: &'a str,
}

/// How one nested array reads back.
#[derive(Debug)]
enum Shape<'a> {
    /// `ref_many`: the visible targets' ids.
    Links(Target<'a>),
    /// `children` without sub-fields: the visible children's ids.
    Ids,
    /// `children` with sub-fields: the rows, their references joined like the root's.
    Rows(Vec<Target<'a>>),
}

/// One `Read` and how to turn its answer into records.
pub struct Plan<'a> {
    pub read: Read,
    sel: Selection<'a>,
    refs: Vec<Target<'a>>,
    nested: Vec<(&'a Field, Shape<'a>)>,
}

/// Builds the joins and nested reads, with one compiler and unique aliases.
struct Builder<'a, 'c> {
    reg: &'a Registry,
    caller: &'c Caller,
    compiler: &'c mut Compiler<'a>,
    /// Read scopes per related model; `None` when the caller may not read it.
    scopes: HashMap<ModelRef, Option<Scope>>,
    next: usize,
    /// Related rows per record and nested field (`related_limit`).
    cap: u32,
}

fn root_alias() -> Result<Ident, ApiError> {
    ident(ROOT_ALIAS)
}

fn at(alias: &Ident, column: &Ident) -> Col {
    Col {
        alias: alias.clone(),
        column: column.clone(),
    }
}

/// `order` moved from the root alias to `alias`.
fn rebase_order(order: Vec<OrderBy>, from: &Ident, alias: &Ident) -> Vec<OrderBy> {
    order
        .into_iter()
        .map(|mut o| {
            if o.col.alias == *from {
                o.col.alias = alias.clone();
            }
            o
        })
        .collect()
}

fn model(reg: &Registry, handle: ModelRef) -> Result<&Model, ApiError> {
    reg.get(handle)
        .ok_or_else(|| ApiError::internal("model handle from another registry"))
}

impl<'a> Builder<'a, '_> {
    fn alias(&mut self, prefix: &str) -> Result<Ident, ApiError> {
        self.next += 1;
        ident(&format!("{prefix}{}", self.next))
    }

    /// The caller's read scope on `handle`, compiled once per statement.
    fn scope(&mut self, handle: ModelRef) -> Result<Option<Scope>, ApiError> {
        if let Some(s) = self.scopes.get(&handle) {
            return Ok(s.clone());
        }
        let s = match self
            .compiler
            .access(handle, &self.caller.roles, Operation::Read)
        {
            Ok(Access::Allow(scope)) => Some(scope),
            Ok(Access::Deny) => None,
            Err(errors) => return Err(ApiError::compile(&errors, "")),
        };
        self.scopes.insert(handle, s.clone());
        Ok(s)
    }

    /// The scope's rows rebased onto `alias`; `FALSE` when the caller may not read the model.
    fn rows_at(&mut self, handle: ModelRef, alias: &Ident) -> Result<Cond, ApiError> {
        let root = root_alias()?;
        Ok(self
            .scope(handle)?
            .map_or(Cond::False, |s| s.rows.rebase(&root, alias)))
    }

    /// The join for the record `column` names in `target`.
    fn join(
        &mut self,
        column: Col,
        target: ModelRef,
        inner: bool,
    ) -> Result<(RefJoin, Target<'a>), ApiError> {
        let m = model(self.reg, target)?;
        let alias = self.alias("r")?;
        let display = m
            .display
            .as_deref()
            .and_then(|d| m.field(d))
            .filter(|f| !f.secret)
            .and_then(Field::column)
            .cloned();
        let t = Target { model: &m.id };
        let filter = self.rows_at(target, &alias)?;
        Ok((
            RefJoin {
                column,
                from: TableRef {
                    table: m.table.clone(),
                    alias,
                },
                filter,
                display,
                inner,
            },
            t,
        ))
    }

    /// The nested read of one `ref_many` or `children` field.
    fn nested(
        &mut self,
        field: &'a Field,
        rows: Option<&Selection<'a>>,
    ) -> Result<(Nested, Shape<'a>), ApiError> {
        let Some(target) = field.target else {
            return Err(ApiError::internal(&format!("{} has no target", field.name)));
        };
        let root = root_alias()?;
        let parent = sys("id")?;
        let alias = self.alias("n")?;
        if let Storage::Link(table) = &field.storage {
            let target_col = at(&alias, &ident(LINK_TARGET)?);
            let (join, t) = self.join(target_col.clone(), target, true)?;
            return Ok((
                Nested {
                    from: TableRef {
                        table: table.clone(),
                        alias: alias.clone(),
                    },
                    columns: vec![target_col.clone()],
                    join: (at(&alias, &ident(LINK_SOURCE)?), parent),
                    filter: Cond::True,
                    refs: vec![join],
                    order: vec![OrderBy {
                        col: target_col,
                        dir: Dir::Asc,
                        nulls_first: false,
                    }],
                    cap: self.cap,
                },
                Shape::Links(t),
            ));
        }
        let FieldKind::Children { inverse, .. } = &field.kind else {
            return Err(ApiError::internal(&format!(
                "{} is not related",
                field.name
            )));
        };
        let m = model(self.reg, target)?;
        let Some(inverse) = m.field(inverse).and_then(Field::column) else {
            return Err(ApiError::internal(&format!(
                "{} has no inverse column",
                field.name
            )));
        };
        let filter = self.rows_at(target, &alias)?;
        let order = match self.scope(target)? {
            Some(scope) => {
                let order = self
                    .compiler
                    .order(&scope, &[])
                    .map_err(|e| ApiError::compile(&e, ""))?;
                rebase_order(order, &root, &alias)
            }
            None => vec![OrderBy {
                col: at(&alias, &ident("id")?),
                dir: Dir::Asc,
                nulls_first: false,
            }],
        };
        let (columns, refs, shape) = match rows {
            Some(sel) => {
                let columns: Vec<Col> = sel.columns.iter().map(|c| at(&alias, &c.column)).collect();
                let mut refs = Vec::with_capacity(sel.refs.len());
                let mut targets = Vec::with_capacity(sel.refs.len());
                for &(index, t) in &sel.refs {
                    let (j, t) = self.join(columns[index].clone(), t, false)?;
                    refs.push(j);
                    targets.push(t);
                }
                (columns, refs, Shape::Rows(targets))
            }
            None => (vec![at(&alias, &ident("id")?)], vec![], Shape::Ids),
        };
        Ok((
            Nested {
                from: TableRef {
                    table: m.table.clone(),
                    alias: alias.clone(),
                },
                columns,
                join: (at(&alias, inverse), parent),
                filter,
                refs,
                order,
                cap: self.cap,
            },
            shape,
        ))
    }
}

/// The one statement for `sel` over the rows of `root`, with the count when `count` is set and at
/// most `cap` related rows per record and nested field (the caller's `related_limit`).
///
/// # Errors
/// Compile errors of a related model's scope or order; internal errors for a broken registry.
pub fn plan<'a>(
    reg: &'a Registry,
    caller: &Caller,
    compiler: &mut Compiler<'a>,
    sel: Selection<'a>,
    root: Select,
    count: Option<u32>,
    cap: u32,
) -> Result<Plan<'a>, ApiError> {
    let mut b = Builder {
        reg,
        caller,
        compiler,
        scopes: HashMap::new(),
        next: 0,
        cap,
    };
    let mut joins = Vec::with_capacity(sel.refs.len());
    let mut refs = Vec::with_capacity(sel.refs.len());
    for &(index, target) in &sel.refs {
        let (j, t) = b.join(sel.columns[index].clone(), target, false)?;
        joins.push(j);
        refs.push(t);
    }
    let mut nested = Vec::with_capacity(sel.related.len());
    let mut shapes = Vec::with_capacity(sel.related.len());
    for r in &sel.related {
        let (n, shape) = b.nested(r.field, r.rows.as_ref())?;
        nested.push(n);
        shapes.push((r.field, shape));
    }
    Ok(Plan {
        read: Read {
            root,
            refs: joins,
            nested,
            count,
        },
        sel,
        refs,
        nested: shapes,
    })
}

/// Records the joined record in the `refs` side table (its display, `null` when its model has no
/// display field) and returns its id as JSON.
fn note(refs: &mut Map<String, Json>, t: Target<'_>, j: &Joined) -> Json {
    let Some(id) = j.id else {
        return Json::Null;
    };
    let names = refs
        .entry(t.model.to_owned())
        .or_insert_with(|| Json::Object(Map::new()));
    if let Json::Object(names) = names {
        names.insert(id.to_string(), to_json(j.display.clone()));
    }
    Json::from(id)
}

/// One row as a JSON object: `names` zipped with `columns`, each reference replaced by the id the
/// caller may see.
fn object(
    sel: &Selection<'_>,
    columns: Vec<Option<Value>>,
    joined: &[Joined],
    targets: &[Target<'_>],
    refs: &mut Map<String, Json>,
) -> Map<String, Json> {
    let mut record = Map::new();
    for (name, value) in sel.names.iter().zip(columns) {
        record.insert((*name).to_owned(), to_json(value));
    }
    for (((index, _), j), t) in sel.refs.iter().zip(joined).zip(targets) {
        let id = note(refs, *t, j);
        if let Some(name) = sel.names.get(*index) {
            record.insert((*name).to_owned(), id);
        }
    }
    record
}

/// The JSON value of one nested array.
fn related(
    shape: &Shape<'_>,
    sel: Option<&Selection<'_>>,
    n: NestedRows,
    refs: &mut Map<String, Json>,
) -> Json {
    let list = n.rows.into_iter().filter_map(|row| match shape {
        Shape::Links(t) => row.refs.first().map(|j| note(refs, *t, j)),
        Shape::Ids => match row.columns.first() {
            Some(Some(Value::Int(id))) => Some(Json::from(*id)),
            _ => None,
        },
        Shape::Rows(targets) => {
            sel.map(|sel| Json::Object(object(sel, row.columns, &row.refs, targets, refs)))
        }
    });
    Json::Array(list.collect())
}

impl Plan<'_> {
    /// The answer as records and side tables.
    #[must_use]
    pub fn answer(&self, found: ReadRows) -> Found {
        let mut out = Found {
            count: found.count,
            ..Found::default()
        };
        for row in found.rows {
            let id = row_id(&row.columns);
            let mut record = object(&self.sel, row.columns, &row.refs, &self.refs, &mut out.refs);
            for ((r, (field, shape)), n) in
                self.sel.related.iter().zip(&self.nested).zip(row.nested)
            {
                if n.more
                    && let Some(id) = id
                {
                    let ids = out
                        .more
                        .entry(field.name.clone())
                        .or_insert_with(|| Json::Array(Vec::new()));
                    if let Json::Array(ids) = ids {
                        ids.push(Json::from(id));
                    }
                }
                record.insert(
                    field.name.clone(),
                    related(shape, r.rows.as_ref(), n, &mut out.refs),
                );
            }
            out.records.push(Json::Object(record));
        }
        out
    }
}
