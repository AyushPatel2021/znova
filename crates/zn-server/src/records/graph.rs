//! A read as one statement (CLAUDE.md rule 17): the selection becomes one `query::Read`, with every
//! `ref` joined under its target's read scope (an unreadable record comes back as `null`, its display
//! beside it otherwise), `ref_many` and `children` nested and cut at the read's `related_limit`, and
//! the capped count beside the page. The answer becomes JSON records plus two side tables
//! (`docs/decisions.md` 7.1 "The HTTP record API"), and the cursor of the next page:
//!
//! - `refs`: `{"<model id>": {"<id>": <display>}}`, the display of every record a returned reference
//!   names; `null` for a model without a display field, so every referenced record is listed;
//! - `more`: `{"<field>": {"<record id>": <cursor>}}`, the records whose related list was cut, each
//!   with the cursor that continues it (`POST .../records/{id}/related/{field}`, `after`);
//! - `next`: the cursor after the page's last row (`records/cursor.rs`).
//!
//! The sort keys of the page and of every related list are read with the rows (appended to the
//! columns when not selected, never returned), so each cursor is built from the rows themselves.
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
use zn_sql::db::{Counted, Joined, NestedRows, ReadRows};
use zn_sql::query::{Col, Cond, Dir, Nested, OrderBy, Read, RefJoin, Select, TableRef, Value};
use zn_sql::{Ident, keyset};

use super::cursor::Keys;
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
    /// The cursor of the next page, when the page may not be the last.
    pub next: Option<String>,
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
    nested: Vec<(&'a Field, Shape<'a>, Keys)>,
    /// The page's sort keys among the root columns.
    keys: Keys,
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
    ) -> Result<(Nested, Shape<'a>, Keys), ApiError> {
        let Some(target) = field.target else {
            return Err(ApiError::internal(&format!("{} has no target", field.name)));
        };
        let root = root_alias()?;
        let parent = sys("id")?;
        let alias = self.alias("n")?;
        if let Storage::Link(table) = &field.storage {
            let target_col = at(&alias, &ident(LINK_TARGET)?);
            let (join, t) = self.join(target_col.clone(), target, true)?;
            let mut columns = vec![target_col.clone()];
            let keys = Keys::links(
                model(self.reg, target)?,
                &field.name,
                &mut columns,
                &target_col,
            );
            return Ok((
                Nested {
                    from: TableRef {
                        table: table.clone(),
                        alias: alias.clone(),
                    },
                    columns,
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
                keys,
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
        let (mut columns, refs, shape) = match rows {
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
        let keys = Keys::of(m, Some(&field.name), &mut columns, &order)?;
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
            keys,
        ))
    }
}

/// The one statement for `sel` over the rows of `root` of `root_model`, with at most `cap` related
/// rows per record and nested field (the caller's `related_limit`); no count (a caller that wants
/// one sets `read.count`).
///
/// # Errors
/// Compile errors of a related model's scope or order; internal errors for a broken registry.
pub fn plan<'a>(
    reg: &'a Registry,
    caller: &Caller,
    compiler: &mut Compiler<'a>,
    root_model: &Model,
    sel: Selection<'a>,
    mut root: Select,
    cap: u32,
) -> Result<Plan<'a>, ApiError> {
    let keys = Keys::of(root_model, None, &mut root.columns, &root.order)?;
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
        let (n, shape, keys) = b.nested(r.field, r.rows.as_ref())?;
        nested.push(n);
        shapes.push((r.field, shape, keys));
    }
    Ok(Plan {
        read: Read {
            root,
            refs: joins,
            nested,
            count: None,
        },
        sel,
        refs,
        nested: shapes,
        keys,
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
    /// The answer as records and side tables. `page`: the rows the page may hold when a next page
    /// may follow (a search, a read cut below its ids); a page that comes back full then carries
    /// `next`, the cursor after its last row (the page after the last full one may be empty).
    ///
    /// # Errors
    /// Internal, for a row without its sort keys (never sent: the read selects them).
    pub fn answer(&self, found: ReadRows, page: Option<u32>) -> Result<Found, ApiError> {
        let mut out = Found {
            count: found.count,
            ..Found::default()
        };
        let full = page.is_some_and(|n| n > 0 && usize::try_from(n).ok() == Some(found.rows.len()));
        if full && let Some(row) = found.rows.last() {
            out.next = Some(self.keys.after(&row.columns)?);
        }
        for row in found.rows {
            let id = row_id(&row.columns);
            let mut record = object(&self.sel, row.columns, &row.refs, &self.refs, &mut out.refs);
            for ((r, (field, shape, keys)), n) in
                self.sel.related.iter().zip(&self.nested).zip(row.nested)
            {
                if n.more
                    && let Some(id) = id
                {
                    let cursor = continuing(keys, &n)?;
                    let cut = out
                        .more
                        .entry(field.name.clone())
                        .or_insert_with(|| Json::Object(Map::new()));
                    if let Json::Object(cut) = cut {
                        cut.insert(id.to_string(), Json::String(cursor));
                    }
                }
                record.insert(
                    field.name.clone(),
                    related(shape, r.rows.as_ref(), n, &mut out.refs),
                );
            }
            out.records.push(Json::Object(record));
        }
        Ok(out)
    }

    /// Starts the page after the row `cursor` names (`after` of a search or read): the rows past it
    /// in the page's order, beside the scope and filter (`zn_sql::keyset`).
    ///
    /// # Errors
    /// `400 ZN-H457` for a cursor of another model or order, longer than `max_bytes`
    /// (`ZN_CURSOR_MAX_BYTES`), or with keys that do not parse.
    pub fn after(&mut self, cursor: &str, max_bytes: usize) -> Result<(), ApiError> {
        if let Some(values) = self.keys.spec.decode(cursor, max_bytes)? {
            let past = keyset(&self.read.root.order, &values, &self.keys.nullable);
            let filter = std::mem::replace(&mut self.read.root.filter, Cond::True);
            self.read.root.filter = Cond::And(vec![filter, past]);
        }
        Ok(())
    }

    /// Starts related list `index` after the row `cursor` names (`after` of a page of one list).
    ///
    /// # Errors
    /// As [`Plan::after`]; internal for an index past the lists.
    pub fn after_related(
        &mut self,
        index: usize,
        cursor: &str,
        max_bytes: usize,
    ) -> Result<(), ApiError> {
        let (Some((_, _, keys)), Some(n)) =
            (self.nested.get(index), self.read.nested.get_mut(index))
        else {
            return Err(ApiError::internal("related list index past the read"));
        };
        if let Some(values) = keys.spec.decode(cursor, max_bytes)? {
            let past = keyset(&n.order, &values, &keys.nullable);
            let filter = std::mem::replace(&mut n.filter, Cond::True);
            n.filter = Cond::And(vec![filter, past]);
        }
        Ok(())
    }

    /// A page of the first related list of the first record: the list as the record would hold it,
    /// the `refs` side table, and the cursor of the next page when the list goes on. `None` when the
    /// record is not there (missing or unreadable, which look the same).
    ///
    /// # Errors
    /// As [`Plan::answer`].
    pub fn list(&self, found: ReadRows) -> Result<Option<Page>, ApiError> {
        let Some(row) = found.rows.into_iter().next() else {
            return Ok(None);
        };
        let (Some(n), Some((r, (_, shape, keys)))) = (
            row.nested.into_iter().next(),
            self.sel.related.first().zip(self.nested.first()),
        ) else {
            return Ok(None);
        };
        let next = if n.more {
            Some(continuing(keys, &n)?)
        } else {
            None
        };
        let mut refs = Map::new();
        let list = related(shape, r.rows.as_ref(), n, &mut refs);
        Ok(Some((list, refs, next)))
    }
}

/// One page of a related list: the list, its `refs` side table, and the next page's cursor.
pub type Page = (Json, Map<String, Json>, Option<String>);

/// The cursor that continues a related list after its last row shown (from its start when none
/// was).
fn continuing(keys: &Keys, n: &NestedRows) -> Result<String, ApiError> {
    n.rows.last().map_or_else(
        || Ok(keys.spec.encode(None)),
        |row| keys.after(&row.columns),
    )
}
