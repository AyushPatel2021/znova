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
//! - `next`: the cursor after the page's last row (`records/cursor.rs`);
//! - `deferred` (only when there is one): `{"<field>": {"<record id>": <bytes>}}`, the values left
//!   out of the records listed for their size (`docs/decisions.md` section 3 "Bytes and memory in
//!   flight"); such a value reads `null` in its record, so it is never mistaken for the value, and a
//!   client that writes the record back leaves it out;
//! - `masked` (only when there is one): `{"<field>": [<record id>, ...]}`, the records listed whose
//!   field the caller may not read (`docs/decisions.md` section 7 "Masked columns"), a child row's
//!   field as `<list>.<field>`; such a value reads `null`, and the list never says whether the record
//!   has one.
//!
//! The answer is written straight into the response bytes in one pass over the rows
//! (`records/json.rs`), with the keys of each object in byte order as before. A page the answer
//! budget ended early carries `next` like a full one.
//!
//! The sort keys of the page and of every related list are read with the rows (appended to the
//! columns when not selected, never returned), so each cursor is built from the rows themselves.
//!
//! All the scopes in one statement come from one `Compiler`. The joins get their own aliases (`r1`,
//! `n1`, ...), names the compiler never gives an `Exists` table, so a scope rebased onto one cannot
//! capture another table's columns.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use zn_engine::compile::{Access, Compiler, ROOT_ALIAS, Scope};
use zn_engine::manifest::FieldKind;
use zn_engine::physical::{LINK_SOURCE, LINK_TARGET};
use zn_engine::registry::{Field, Model, ModelRef, Operation, Registry, Storage};
use zn_sql::db::{
    Deferred, FileMeta, GroupedRows, Joined, NestedRow, NestedRows, ReadRow, ReadRows,
};
use zn_sql::query::{
    Col, Cond, Dir, FileJoin, GroupRecords, KeyPath, Mask, Names, Nested, NestedNames, OrderBy,
    Read, RefJoin, Select, TableRef, Value,
};
use zn_sql::{Ident, keyset};

use super::cursor::Keys;
use super::fields::{Selection, row_id};
use super::json::{Body, First, Out, id_key};
use super::{ident, sys};
use crate::caller::Caller;
use crate::error::ApiError;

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
    refs: Vec<Target<'a>>,
    nested: Vec<(&'a Field, Shape<'a>, Keys)>,
    /// The page's sort keys among the root columns.
    keys: Keys,
    /// The record's keys in output order.
    layout: Layout<'a>,
    /// Per related field, the keys of its child rows when they are read as rows.
    children: Vec<Option<Layout<'a>>>,
    /// The field each root column is read for; the sort keys after them have none.
    fields: Vec<&'a str>,
    /// The same per related field, for its child rows.
    child_fields: Vec<Vec<&'a str>>,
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

/// The column of the display field of `m`, when it has a stored one the caller reads; without one a
/// reference shows its id alone.
fn display_column(reg: &Registry, m: &Model, caller: &Caller) -> Option<Ident> {
    reg.rights(m, &caller.roles)
        .field(m.display.as_deref()?)
        .and_then(Field::column)
        .cloned()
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
        let display = display_column(self.reg, m, self.caller);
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
                    files: Vec::new(),
                    order: vec![OrderBy {
                        col: target_col,
                        dir: Dir::Asc,
                        nulls_first: false,
                    }],
                    cap: self.cap,
                    masks: Vec::new(),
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
        let (mut columns, refs, files, shape) = match rows {
            Some(sel) => {
                let columns: Vec<Col> = sel.columns.iter().map(|c| at(&alias, &c.column)).collect();
                let mut refs = Vec::with_capacity(sel.refs.len());
                let mut targets = Vec::with_capacity(sel.refs.len());
                for &(index, t) in &sel.refs {
                    let (j, t) = self.join(columns[index].clone(), t, false)?;
                    refs.push(j);
                    targets.push(t);
                }
                let files = self.files(sel, &columns)?;
                (columns, refs, files, Shape::Rows(targets))
            }
            None => (vec![at(&alias, &ident("id")?)], vec![], vec![], Shape::Ids),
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
                files,
                order,
                cap: self.cap,
                masks: Vec::new(),
            },
            shape,
            keys,
        ))
    }

    /// The file joins of `sel`'s `file` references among `columns` (`sel`'s columns, at their
    /// table's alias): each file row and its blob under their own aliases (`f1`, `b2`, ...). The
    /// tables' row security and the composite keys keep them to the caller's tenant; a file is
    /// read with the record that references it (docs/decisions.md 7.8).
    fn files(&mut self, sel: &Selection<'a>, columns: &[Col]) -> Result<Vec<FileJoin>, ApiError> {
        sel.files
            .iter()
            .map(|&index| {
                let column = columns
                    .get(index)
                    .cloned()
                    .ok_or_else(|| ApiError::internal("file column index past the selection"))?;
                Ok(FileJoin {
                    column,
                    file: self.alias("f")?,
                    blob: self.alias("b")?,
                })
            })
            .collect()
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
    sel: &Selection<'a>,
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
    let files = b.files(sel, &sel.columns)?;
    let mut nested = Vec::with_capacity(sel.related.len());
    let mut shapes = Vec::with_capacity(sel.related.len());
    for r in &sel.related {
        let (n, shape, keys) = b.nested(r.field, r.rows.as_ref())?;
        nested.push(n);
        shapes.push((r.field, shape, keys));
    }
    let children = sel
        .related
        .iter()
        .map(|r| r.rows.as_ref().map(layout))
        .collect();
    let child_fields = sel
        .related
        .iter()
        .map(|r| r.rows.as_ref().map_or_else(Vec::new, |s| s.names.clone()))
        .collect();
    Ok(Plan {
        layout: layout(sel),
        children,
        fields: sel.names.clone(),
        child_fields,
        read: Read {
            root,
            refs: joins,
            files,
            nested,
            count: None,
            names: names(sel),
            keyset: None,
            arms: Vec::new(),
            masks: Vec::new(),
        },
        refs,
        nested: shapes,
        keys,
    })
}

// ── the answer, written in one pass (C5b: records/json.rs) ──

/// Where one output key of a record takes its value from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Src {
    /// A column, by index into the selection's columns.
    Col(usize),
    /// A `ref` column, by index into the selection's refs: the id the caller may see.
    Ref(usize),
    /// A related list, by index into the selection's related fields.
    Related(usize),
    /// A `file` reference, by index into the selection's files: the file's metadata.
    File(usize),
}

/// A record's keys in output order: byte order, as `serde_json`'s map writes them (the last of
/// two equal names wins, as a map insert does).
type Layout<'a> = Vec<(&'a str, Src)>;

fn layout<'a>(sel: &Selection<'a>) -> Layout<'a> {
    let mut keys: Layout<'a> = sel
        .names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let src = sel
                .refs
                .iter()
                .position(|(c, _)| *c == i)
                .map(Src::Ref)
                .or_else(|| sel.files.iter().position(|c| *c == i).map(Src::File))
                .unwrap_or(Src::Col(i));
            (*name, src)
        })
        .collect();
    keys.extend(
        sel.related
            .iter()
            .enumerate()
            .map(|(r, rel)| (rel.field.name.as_str(), Src::Related(r))),
    );
    // Stable, so equal names stay in insertion order; keep the last of each.
    keys.sort_by(|a, b| a.0.cmp(b.0));
    let mut out: Layout<'a> = Vec::with_capacity(keys.len());
    for k in keys {
        match out.last_mut() {
            Some(last) if last.0 == k.0 => *last = k,
            _ => out.push(k),
        }
    }
    out
}

/// The `refs` side table being gathered: per model, per id (as text, in byte order), its display.
type Refs<'a, 'r> = BTreeMap<&'a str, BTreeMap<String, Option<&'r Value>>>;

/// One row's parts, as the record writer reads them.
struct Parts<'r> {
    columns: &'r [Option<Value>],
    joined: &'r [Joined],
    files: &'r [Option<FileMeta>],
    deferred: &'r [Deferred],
    nested: &'r [NestedRows],
}

impl<'a> Plan<'a> {
    /// Writes the id the caller may see of the record `j` names (or `null`), noting its display.
    fn note<'r>(out: &mut Out, refs: &mut Refs<'a, 'r>, t: Target<'a>, j: &'r Joined) {
        let Some(id) = j.id else {
            out.raw("null");
            return;
        };
        refs.entry(t.model)
            .or_default()
            .insert(id_key(id), j.display.as_ref());
        out.int(id);
    }

    /// Writes one record: its keys in `layout` order.
    fn record<'r>(
        &self,
        out: &mut Out,
        refs: &mut Refs<'a, 'r>,
        layout: &Layout<'a>,
        targets: &[Target<'a>],
        row: &Parts<'r>,
    ) {
        out.raw("{");
        let mut first = First::new();
        for (name, src) in layout {
            out.key(&mut first, name);
            match *src {
                Src::Col(i) => {
                    if row.deferred.iter().any(|d| d.column == i) {
                        out.raw("null");
                    } else {
                        out.value(row.columns.get(i).and_then(Option::as_ref));
                    }
                }
                Src::Ref(k) => match (row.joined.get(k), targets.get(k)) {
                    (Some(j), Some(t)) => Self::note(out, refs, *t, j),
                    _ => out.raw("null"),
                },
                Src::Related(r) => self.related(out, refs, r, row.nested.get(r)),
                Src::File(k) => file(out, row.files.get(k).and_then(Option::as_ref)),
            }
        }
        out.raw("}");
    }

    /// Writes related list `r` of a record.
    fn related<'r>(
        &self,
        out: &mut Out,
        refs: &mut Refs<'a, 'r>,
        r: usize,
        n: Option<&'r NestedRows>,
    ) {
        out.raw("[");
        let mut first = First::new();
        if let (Some(n), Some((_, shape, _))) = (n, self.nested.get(r)) {
            for row in &n.rows {
                match shape {
                    Shape::Links(t) => {
                        if let Some(j) = row.refs.first() {
                            out.next(&mut first);
                            Self::note(out, refs, *t, j);
                        }
                    }
                    Shape::Ids => {
                        if let Some(Some(Value::Int(id))) = row.columns.first() {
                            out.next(&mut first);
                            out.int(*id);
                        }
                    }
                    Shape::Rows(targets) => {
                        if let Some(Some(layout)) = self.children.get(r) {
                            out.next(&mut first);
                            let parts = Parts {
                                columns: &row.columns,
                                joined: &row.refs,
                                files: &row.files,
                                deferred: &row.deferred,
                                nested: &[],
                            };
                            self.record(out, refs, layout, targets, &parts);
                        }
                    }
                }
            }
        }
        out.raw("]");
    }

    /// Writes the `refs` side table.
    fn refs(out: &mut Out, refs: &Refs<'_, '_>) {
        out.raw("{");
        let mut models = First::new();
        for (model, names) in refs {
            out.key(&mut models, model);
            out.raw("{");
            let mut ids = First::new();
            for (id, display) in names {
                out.key(&mut ids, id);
                out.value(*display);
            }
            out.raw("}");
        }
        out.raw("}");
    }

    /// The answer of a search or read as JSON bytes, in one pass over the rows:
    /// `{"capped"?, "count"?, "deferred"?, "masked"?, "more", "next"?, <key>, "refs"}`, `<key>` being
    /// `records` (a list, with `next`) when `many`, else `record` (the first record or `null`).
    /// `page`: the rows the page may hold when a next page may follow (a search, a read cut below
    /// its ids); a page that comes back full, or that the answer budget ended early, then carries
    /// `next`, the cursor after its last row (the page after the last full one may be empty). The
    /// body keeps the rows' answer memory.
    ///
    /// # Errors
    /// Internal, for a row without its sort keys (never sent: the read selects them).
    pub fn write(&self, found: ReadRows, page: Option<u32>, many: bool) -> Result<Body, ApiError> {
        let next = match (page, found.rows.last()) {
            (Some(n), Some(row))
                if found.cut || (n > 0 && usize::try_from(n).ok() == Some(found.rows.len())) =>
            {
                Some(self.keys.after(&row.columns)?)
            }
            _ => None,
        };
        let mut more: BTreeMap<&str, BTreeMap<String, String>> = BTreeMap::new();
        for row in &found.rows {
            let Some(id) = row_id(&row.columns) else {
                continue;
            };
            for ((field, _, keys), n) in self.nested.iter().zip(&row.nested) {
                if n.more {
                    more.entry(field.name.as_str())
                        .or_default()
                        .insert(id_key(id), continuing(keys, n)?);
                }
            }
        }
        let rows = if many {
            &found.rows[..]
        } else {
            &found.rows[..found.rows.len().min(1)]
        };
        let deferred = deferred_table(
            &self.layout,
            rows.iter().map(|r| (&r.columns[..], &r.deferred[..])),
        );
        let mut out = Out::for_size(found.bytes);
        let mut first = First::new();
        out.raw("{");
        if let Some(c) = found.count {
            out.key(&mut first, "capped");
            out.bool(c.capped);
            out.key(&mut first, "count");
            out.int(c.n);
        }
        write_deferred(&mut out, &mut first, &deferred);
        write_masked(&mut out, &mut first, &self.masked_rows(rows));
        out.key(&mut first, "more");
        out.raw("{");
        let mut fields = First::new();
        for (field, cut) in &more {
            out.key(&mut fields, field);
            out.raw("{");
            let mut ids = First::new();
            for (id, cursor) in cut {
                out.key(&mut ids, id);
                out.string(cursor);
            }
            out.raw("}");
        }
        out.raw("}");
        if many {
            out.key(&mut first, "next");
            match &next {
                Some(cursor) => out.string(cursor),
                None => out.raw("null"),
            }
        }
        let mut refs = Refs::new();
        out.key(&mut first, if many { "records" } else { "record" });
        if many {
            out.raw("[");
        }
        let mut records = First::new();
        for row in rows {
            out.next(&mut records);
            let parts = Parts {
                columns: &row.columns,
                joined: &row.refs,
                files: &row.files,
                deferred: &row.deferred,
                nested: &row.nested,
            };
            self.record(&mut out, &mut refs, &self.layout, &self.refs, &parts);
        }
        if many {
            out.raw("]");
        } else if rows.is_empty() {
            out.raw("null");
        }
        out.key(&mut first, "refs");
        Self::refs(&mut out, &refs);
        out.raw("}");
        drop(refs);
        Ok(out.body(found.bytes, found.memory))
    }

    /// Starts the page after the row `cursor` names (`after` of a search or read): the rows past it
    /// in the page's order, beside the scope and filter (`zn_sql::keyset`). With `held` above 0 (a
    /// search page whose first `held` order terms an index holds, `Model::held`) the rows are kept
    /// apart from the filter as branches, at most `budget` (`ZN_KEYSET_SPLIT_BRANCHES`), which the
    /// renderer reads one index range each (`zn_sql::keyset::split`; docs/decisions.md section 3
    /// "Keyset pages split by runs"); the cursor and the rows are the same either way.
    ///
    /// The plan's read takes the keys' closed nullability ([`Keys::nullable`]). With `trusted`
    /// (the nullability a fresh relaxed-column view allows, [`Keys::trusting`]) the same page is
    /// also returned as a read under it, for `zn_sql::Db::read_trusting` to send instead while the
    /// view holds (docs/decisions.md section 3 "A field made optional during a rolling deploy").
    ///
    /// # Errors
    /// `400 ZN-H457` for a cursor of another model or order, longer than `max_bytes`
    /// (`ZN_CURSOR_MAX_BYTES`), or with keys that do not parse.
    pub fn after(
        &mut self,
        cursor: &str,
        max_bytes: usize,
        held: usize,
        budget: usize,
        trusted: Option<&[bool]>,
    ) -> Result<Option<Read>, ApiError> {
        let Some(values) = self.keys.spec.decode(cursor, max_bytes)? else {
            return Ok(None);
        };
        let open = trusted.map(|nullable| {
            let mut read = self.read.clone();
            past(&mut read, &values, nullable, held, budget);
            read
        });
        past(&mut self.read, &values, &self.keys.nullable, held, budget);
        Ok(open)
    }

    /// Starts related list `index` after the row `cursor` names (`after` of a page of one list);
    /// `true` when a keyset now continues it (a cursor past a row, not the list's start).
    ///
    /// # Errors
    /// As [`Plan::after`]; internal for an index past the lists.
    pub fn after_related(
        &mut self,
        index: usize,
        cursor: &str,
        max_bytes: usize,
    ) -> Result<bool, ApiError> {
        let (Some((_, _, keys)), Some(n)) =
            (self.nested.get(index), self.read.nested.get_mut(index))
        else {
            return Err(ApiError::internal("related list index past the read"));
        };
        let Some(values) = keys.spec.decode(cursor, max_bytes)? else {
            return Ok(false);
        };
        let past = keyset(&n.order, &values, &keys.nullable);
        let filter = std::mem::replace(&mut n.filter, Cond::True);
        n.filter = Cond::And(vec![filter, past]);
        Ok(true)
    }

    /// A page of the first related list of the first record as JSON bytes:
    /// `{"deferred"?, "masked"?, "next", "records", "refs"}`, the list as the record would hold it, and the
    /// cursor of the next page when the list goes on. `None` when the record is not there
    /// (missing or unreadable, which look the same).
    ///
    /// # Errors
    /// As [`Plan::write`].
    pub fn list(&self, found: ReadRows) -> Result<Option<Body>, ApiError> {
        let Some(row) = found.rows.first() else {
            return Ok(None);
        };
        let (Some(n), Some((_, _, keys))) = (row.nested.first(), self.nested.first()) else {
            return Ok(None);
        };
        let next = if n.more {
            Some(continuing(keys, n)?)
        } else {
            None
        };
        let deferred = match self.children.first() {
            Some(Some(layout)) => deferred_table(
                layout,
                n.rows.iter().map(|r| (&r.columns[..], &r.deferred[..])),
            ),
            _ => Deferreds::new(),
        };
        let mut out = Out::for_size(found.bytes);
        let mut first = First::new();
        let mut refs = Refs::new();
        out.raw("{");
        write_deferred(&mut out, &mut first, &deferred);
        let mut masked = Masked::new();
        self.masked_children(&mut masked, 0, "", &n.rows);
        write_masked(&mut out, &mut first, &masked);
        out.key(&mut first, "next");
        match &next {
            Some(cursor) => out.string(cursor),
            None => out.raw("null"),
        }
        out.key(&mut first, "records");
        self.related(&mut out, &mut refs, 0, Some(n));
        out.key(&mut first, "refs");
        Self::refs(&mut out, &refs);
        out.raw("}");
        drop(refs);
        Ok(Some(out.body(found.bytes, found.memory)))
    }

    /// The page's keys nullable as `view` allows, when that differs from their closed nullability
    /// ([`Keys::trusting`]).
    #[must_use]
    pub fn trusting(&self, view: &crate::relaxed::Relaxed) -> Option<Vec<bool>> {
        self.keys.trusting(view)
    }

    /// The keys of related list `index`, `None` past the lists.
    #[must_use]
    pub fn related_keys(&self, index: usize) -> Option<&Keys> {
        self.nested.get(index).map(|(_, _, keys)| keys)
    }
}

/// The cursor that continues a related list after its last row shown (from its start when none
/// was).
fn continuing(keys: &Keys, n: &NestedRows) -> Result<String, ApiError> {
    n.rows.last().map_or_else(
        || Ok(keys.spec.encode(None)),
        |row| keys.after(&row.columns),
    )
}

/// The `deferred` side table: per field, per record id (as text, in byte order), the size of the
/// value left out.
type Deferreds<'a> = BTreeMap<&'a str, BTreeMap<String, u64>>;

/// The values `rows` (columns and deferred columns) left out, by their names in `layout`.
fn deferred_table<'a, 'r>(
    layout: &Layout<'a>,
    rows: impl Iterator<Item = (&'r [Option<Value>], &'r [Deferred])>,
) -> Deferreds<'a> {
    let mut table = Deferreds::new();
    for (columns, deferred) in rows {
        let Some(Some(Value::Int(id))) = columns.first() else {
            continue;
        };
        for d in deferred {
            let name = layout.iter().find_map(|(name, src)| match src {
                Src::Col(i) if *i == d.column => Some(*name),
                _ => None,
            });
            if let Some(name) = name {
                table.entry(name).or_default().insert(id_key(*id), d.bytes);
            }
        }
    }
    table
}

/// Writes `"deferred": {...}` when a value was left out.
fn write_deferred(out: &mut Out, first: &mut First, table: &Deferreds<'_>) {
    if table.is_empty() {
        return;
    }
    out.key(first, "deferred");
    out.raw("{");
    let mut fields = First::new();
    for (field, sizes) in table {
        out.key(&mut fields, field);
        out.raw("{");
        let mut ids = First::new();
        for (id, bytes) in sizes {
            out.key(&mut ids, id);
            out.count(*bytes);
        }
        out.raw("}");
    }
    out.raw("}");
}

/// The byte lengths of the names `sel`'s answer is written under, so zn-sql counts the keys the
/// writer emits (a field renamed since its column was created keeps its own name).
fn names(sel: &Selection<'_>) -> Names {
    let len = |name: &str| u32::try_from(name.len()).unwrap_or(u32::MAX);
    Names {
        root: sel.names.iter().map(|n| len(n)).collect(),
        nested: sel
            .related
            .iter()
            .map(|r| NestedNames {
                list: len(&r.field.name),
                columns: r
                    .rows
                    .as_ref()
                    .map_or_else(Vec::new, |rows| rows.names.iter().map(|n| len(n)).collect()),
            })
            .collect(),
    }
}

/// Starts `read` after the row whose sort keys are `values`, each key nullable as `nullable` says:
/// split by runs with `held` above 0 ([`Plan::after`]), else one nested condition beside the scope
/// and filter.
fn past(read: &mut Read, values: &[Option<Value>], nullable: &[bool], held: usize, budget: usize) {
    let order = &read.root.order;
    if held > 0 {
        let k = zn_sql::keyset::split(order, values, nullable, held, budget);
        read.keyset = Some(Box::new(k));
        return;
    }
    let after = keyset(order, values, nullable);
    let filter = std::mem::replace(&mut read.root.filter, Cond::True);
    read.root.filter = Cond::And(vec![filter, after]);
}

/// Writes a file reference as the file's metadata, its keys in byte order, or `null` when the
/// field names no file (docs/decisions.md 7.8, the read shape: `previews` is empty until previews
/// are made, and the download `link` comes with the files endpoint).
fn file(out: &mut Out, meta: Option<&FileMeta>) {
    let Some(f) = meta else {
        out.raw("null");
        return;
    };
    let mut first = First::new();
    out.raw("{");
    out.key(&mut first, "id");
    out.int(f.id);
    out.key(&mut first, "name");
    out.string(&f.name);
    out.key(&mut first, "previews");
    out.raw("[]");
    out.key(&mut first, "size");
    out.int(f.size);
    out.key(&mut first, "state");
    out.string(&f.state);
    out.key(&mut first, "type");
    out.string(&f.media_type);
    out.raw("}");
}

// ── The grouped records read (docs/decisions.md 4.2 part 3, #602) ──

/// The joins of a group page's `ref` keys: per `(column, target)`, the record the group's key names
/// under the target's read scope (an unreadable one comes back as no id), aliased `k1`, `k2`, ...
/// (names neither the compiler nor [`plan`] gives), with the target model's id for the `refs` side
/// table. All the scopes come from `compiler`.
///
/// # Errors
/// Compile errors of a target's scope; internal errors for a broken registry.
pub fn key_refs<'a>(
    reg: &'a Registry,
    caller: &Caller,
    compiler: &mut Compiler<'a>,
    keys: &[(Col, ModelRef)],
) -> Result<Vec<(RefJoin, &'a str)>, ApiError> {
    let mut b = Builder {
        reg,
        caller,
        compiler,
        scopes: HashMap::new(),
        next: 0,
        cap: 0,
    };
    keys.iter()
        .map(|(column, target)| {
            let m = model(reg, *target)?;
            let alias = b.alias("k")?;
            let display = display_column(reg, m, caller);
            let filter = b.rows_at(*target, &alias)?;
            Ok((
                RefJoin {
                    column: column.clone(),
                    from: TableRef {
                        table: m.table.clone(),
                        alias,
                    },
                    filter,
                    display,
                    inner: false,
                },
                m.id.as_str(),
            ))
        })
        .collect()
}

impl<'a> Plan<'a> {
    /// The records of each group of a grouped read, from this plan of a search of the same model
    /// (its columns, joins, files and order, the joins under their targets' scopes) moved from the
    /// root alias to `alias`: `keys` the group terms' columns at the root alias with whether each
    /// may hold nulls, `filter` the rows the groups count (the caller's scope and filter, without
    /// the group page's keyset) at the root alias, `cap` records a group, read along `path` (one
    /// index range per group, or one partitioned scan when no index leads with the keys). The plan's
    /// masks move along, in their order.
    ///
    /// # Errors
    /// Internal, for a plan with related lists (a grouped read refuses them first).
    pub fn group_records(
        &self,
        alias: &Ident,
        keys: &[(Col, bool)],
        filter: &Cond,
        cap: u32,
        path: KeyPath,
    ) -> Result<GroupRecords, ApiError> {
        if !self.read.nested.is_empty() {
            return Err(ApiError::internal("a grouped read lists no related rows"));
        }
        let root = root_alias()?;
        let moved = |c: &Col| {
            if c.alias == root {
                at(alias, &c.column)
            } else {
                c.clone()
            }
        };
        Ok(GroupRecords {
            from: TableRef {
                table: self.read.root.from.table.clone(),
                alias: alias.clone(),
            },
            columns: self.read.root.columns.iter().map(moved).collect(),
            keys: keys.iter().map(|(c, n)| (moved(c), *n)).collect(),
            filter: filter.rebase(&root, alias),
            refs: self
                .read
                .refs
                .iter()
                .map(|r| RefJoin {
                    column: moved(&r.column),
                    ..r.clone()
                })
                .collect(),
            files: self
                .read
                .files
                .iter()
                .map(|f| FileJoin {
                    column: moved(&f.column),
                    ..f.clone()
                })
                .collect(),
            order: rebase_order(self.read.root.order.clone(), &root, alias),
            cap,
            names: self.read.names.root.clone(),
            path,
            masks: self
                .read
                .masks
                .iter()
                .map(|m| Mask {
                    columns: m.columns.clone(),
                    shown: m.shown.rebase(&root, alias),
                })
                .collect(),
        })
    }

    /// The answer of a grouped read as JSON bytes, in one pass over the groups:
    /// `{"groups": [{"count", "key", "next", "records", "values"}], "next", "refs"}`. Each group's
    /// `count` is its first value, `values` the rest (its measures, as asked); `key` its keys as
    /// stored (a `ref` key's raw id); `records` as a search writes them; `next` the search cursor
    /// after its last record when its records were cut (from the start when none was kept), else
    /// `null`. The page's `next` is the cursor after the last group's keys (`page`) when `paged`
    /// says the page may continue (`Some(limit)` with a grouping) and the page came back full or
    /// ended early. `refs` names every record a record's `ref` or a `ref` key names, the key joins'
    /// targets in `key_targets`. The body keeps the groups' answer memory.
    ///
    /// # Errors
    /// Internal, for a row without its sort keys (never sent: the read selects them).
    pub fn write_group(
        &self,
        found: GroupedRows,
        key_targets: &[&'a str],
        page: &Keys,
        paged: Option<u32>,
    ) -> Result<Body, ApiError> {
        let next = match (paged, found.groups.last()) {
            (Some(n), Some(g))
                if found.cut || (n > 0 && usize::try_from(n).ok() == Some(found.groups.len())) =>
            {
                Some(page.after(&g.keys)?)
            }
            _ => None,
        };
        let mut out = Out::for_size(found.bytes);
        let mut refs = Refs::new();
        let mut first = First::new();
        out.raw("{");
        out.key(&mut first, "groups");
        out.raw("[");
        let mut groups = First::new();
        for g in &found.groups {
            out.next(&mut groups);
            out.raw("{\"count\":");
            out.value(g.values.first().and_then(Option::as_ref));
            out.raw(",\"key\":[");
            let mut first = First::new();
            for v in &g.keys {
                out.next(&mut first);
                out.value(v.as_ref());
            }
            out.raw("],\"next\":");
            if g.records.more {
                out.string(&continuing(&self.keys, &g.records)?);
            } else {
                out.raw("null");
            }
            out.raw(",\"records\":[");
            let mut records = First::new();
            for row in &g.records.rows {
                out.next(&mut records);
                let parts = Parts {
                    columns: &row.columns,
                    joined: &row.refs,
                    files: &row.files,
                    deferred: &row.deferred,
                    nested: &[],
                };
                self.record(&mut out, &mut refs, &self.layout, &self.refs, &parts);
            }
            out.raw("],\"values\":[");
            let mut first = First::new();
            for v in g.values.iter().skip(1) {
                out.next(&mut first);
                out.value(v.as_ref());
            }
            out.raw("]}");
            for (j, t) in g.key_refs.iter().zip(key_targets) {
                if let Some(id) = j.id {
                    refs.entry(*t)
                        .or_default()
                        .insert(id_key(id), j.display.as_ref());
                }
            }
        }
        out.raw("]");
        let mut masked = Masked::new();
        let fields = self.masked_fields();
        for row in found.groups.iter().flat_map(|g| &g.records.rows) {
            note_masked(&mut masked, "", &fields, &row.columns, &row.hidden);
        }
        write_masked(&mut out, &mut first, &masked);
        out.key(&mut first, "next");
        match &next {
            Some(cursor) => out.string(cursor),
            None => out.raw("null"),
        }
        out.key(&mut first, "refs");
        Self::refs(&mut out, &refs);
        out.raw("}");
        drop(refs);
        Ok(out.body(found.bytes, found.memory))
    }
}

// ── Masked columns (docs/decisions.md section 7 "Masked columns", #1080) ──

/// The `masked` side table: per field, the records whose value the caller may not read.
type Masked = BTreeMap<String, BTreeSet<i64>>;

impl<'a> Plan<'a> {
    /// Per mask of the root, the fields it stands for.
    fn masked_fields(&self) -> Vec<Vec<&'a str>> {
        let root = &self.read.root;
        fields_of(
            &self.read.masks,
            &root.from.alias,
            &root.columns,
            &self.fields,
        )
    }

    /// The values the page `rows` leaves out, the child rows' under their list.
    fn masked_rows(&self, rows: &[ReadRow]) -> Masked {
        let mut table = Masked::new();
        let fields = self.masked_fields();
        for row in rows {
            note_masked(&mut table, "", &fields, &row.columns, &row.hidden);
        }
        for (k, (field, _, _)) in self.nested.iter().enumerate() {
            let under = format!("{}.", field.name);
            let lists = rows.iter().filter_map(|r| r.nested.get(k));
            for list in lists {
                self.masked_children(&mut table, k, &under, &list.rows);
            }
        }
        table
    }

    /// The values the rows of related list `k` leave out, each field's name after `under`.
    fn masked_children(&self, table: &mut Masked, k: usize, under: &str, rows: &[NestedRow]) {
        let (Some(n), Some(names)) = (self.read.nested.get(k), self.child_fields.get(k)) else {
            return;
        };
        let fields = fields_of(&n.masks, &n.from.alias, &n.columns, names);
        for row in rows {
            note_masked(table, under, &fields, &row.columns, &row.hidden);
        }
    }
}

/// Per mask, the `fields` (one per column of `columns`, which may hold more) it stands for.
fn fields_of<'a>(
    masks: &[Mask],
    alias: &Ident,
    columns: &[Col],
    fields: &[&'a str],
) -> Vec<Vec<&'a str>> {
    masks
        .iter()
        .map(|m| {
            columns
                .iter()
                .zip(fields)
                .filter(|(c, _)| m.names(alias, c))
                .map(|(_, name)| *name)
                .collect()
        })
        .collect()
}

/// Notes the record of `columns` (its id first) under every field the masks `hidden` stand for.
fn note_masked(
    table: &mut Masked,
    under: &str,
    fields: &[Vec<&str>],
    columns: &[Option<Value>],
    hidden: &[usize],
) {
    let Some(Some(Value::Int(id))) = columns.first() else {
        return;
    };
    for name in hidden.iter().filter_map(|i| fields.get(*i)).flatten() {
        table
            .entry(format!("{under}{name}"))
            .or_default()
            .insert(*id);
    }
}

/// Writes `"masked": {...}` when a value was left out.
fn write_masked(out: &mut Out, first: &mut First, table: &Masked) {
    if table.is_empty() {
        return;
    }
    out.key(first, "masked");
    out.raw("{");
    let mut fields = First::new();
    for (field, ids) in table {
        out.key(&mut fields, field);
        out.raw("[");
        let mut each = First::new();
        for id in ids {
            out.next(&mut each);
            out.int(*id);
        }
        out.raw("]");
    }
    out.raw("}");
}

#[cfg(test)]
mod tests;
