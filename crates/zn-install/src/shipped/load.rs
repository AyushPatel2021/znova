//! Loads checked shipped files for one tenant (`docs/decisions.md` 5 "Shipped data"), one transaction
//! per module, as the application role: a trusted framework write (no caller scope or record rules)
//! through the write path of `zn-logic`: static defaults, function defaults and stored computes before
//! the insert, recomputes of what watches the rows and their logic constraints before the commit. A
//! broken constraint rolls the module's records back (`ZN-M089`), and so does a call whose records
//! read a batch over the logic input limit or its answer memory (`ZN-L612`): both depend on the
//! tenant's own records, so they hold that tenant and the run carries on.
//!
//! Per key: a new one is created; one loaded before gets the fields whose shipped value changed since
//! the last load, but only where the record still holds what was last shipped (the tenant has not
//! changed it); a key whose record the tenant deleted is left alone; a key no longer in the files is
//! retired in `zn_module_data`, its record kept. Framework writes record no user: `created_by` and
//! `updated_by` are null, and an update bumps `version` and `updated_at` like any write, so an edit
//! begun before it fails on the version instead of overwriting it. Logic receives `user`, `company`
//! as null and `tz` as `UTC`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::SystemTime;

use serde_json::{Map, Value as Json, json};
use zn_engine::compile::ROOT_ALIAS;
use zn_engine::manifest::{Constraint, FieldKind};
use zn_engine::money::Write;
use zn_engine::physical::{LINK_SOURCE, LINK_TARGET};
use zn_engine::registry::{DateFill, Field, Model, ModelRef, Storage};
use zn_logic::mixed::{Had, Kept, KeptTotals};
use zn_logic::{
    Broken, Change, Create, Effects, Halving, LogicFault, NewRow, Plan, prepare, values,
};
use zn_sql::query::{
    CmpOp, Col, Cond, DeleteLinks, Insert, RowLock, Select, TableRef, TenantId, Update, Value,
};
use zn_sql::sequence::{self, InsertFill, Numbered, Numbering};
use zn_sql::{DbError, Ident, Tx};

use super::store::{self, New, Row};
use super::value::{self, KeyRef, Shipped};
use super::{File, Kind, Loaded, Record};
use crate::error::{InstallError, RefusedBy};
use crate::record::now;
use crate::retrying::retrying;
use crate::tenant::Context;

/// (module, model stable id, key): a shipped record's stable external key.
type Key = (String, u32, String);

/// What the tenant has of one key.
#[derive(Debug, Clone)]
struct Entry {
    row: i64,
    kind: Kind,
    record: i64,
    shipped: Map<String, Json>,
    retired: bool,
}

/// Loads `c.files` for `tenant`, module by module in install order.
///
/// With `frozen_refs` (every tenant but a held one), a reference the records' own logic sets (a
/// function default, a stored compute, a recompute of what watches them) that would point at a
/// record a delete job is deleting rolls the module back with [`InstallError::Frozen`], so the
/// walk passes the tenant over (docs/decisions.md 2.2 "Deletes too big for one request").
///
/// A total the tenant `had` whose rows mix currencies keeps its stored value and is returned beside
/// the report ([`Effects::keep_mixed`]), once however many modules' data reach it; a new one is
/// left to its recompute pass, and of a record the data itself creates it is `ZN-M160`.
///
/// # Errors
/// `ZN-M089` broken logic constraints or a batch over the logic input limit, `ZN-M090` records the
/// database refuses, `ZN-M096` ([`InstallError::Frozen`]), `ZN-M080`, `ZN-M081`.
pub(crate) async fn run(
    c: &Context<'_>,
    tenant: TenantId,
    frozen_refs: bool,
    had: &Had,
) -> Result<(Loaded, KeptTotals), InstallError> {
    let kinds: &[Kind] = if c.demo {
        &[Kind::Data, Kind::Demo]
    } else {
        &[Kind::Data]
    };
    let mut total = Loaded::default();
    let mut mixed = Kept::default();
    for module in c.registry.modules() {
        let files: Vec<&File> = c.files.iter().filter(|f| f.module == module.name).collect();
        let step = format!("loading the shipped data of {}", module.name);
        // One transaction per module, tried again from scratch (a new `Load`) after a lost deadlock.
        let attempt = async || {
            let from = (frozen_refs, had, &mixed);
            load_module(c, tenant, &module.name, &files, kinds, &step, from).await
        };
        let (loaded, kept) = retrying(c.retry, &step, attempt).await?;
        total.add(loaded);
        // What it was given and what it met: a later module's data may have settled an earlier one.
        mixed = kept;
    }
    Ok((total, mixed.totals()))
}

/// The params logic receives for a framework write: no user, no company, UTC.
fn params() -> Json {
    let millis = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let millis = u64::try_from(millis).unwrap_or(u64::MAX);
    json!({
        "now": millis,
        "today": millis / 86_400_000,
        "tz": "UTC",
        "user": null,
        "company": null,
        "companies": [],
    })
}

fn ident(s: &str) -> Result<Ident, InstallError> {
    Ident::new(s).map_err(|e| InstallError::Record(e.to_string()))
}

fn root(model: &Model) -> Result<TableRef, InstallError> {
    Ok(TableRef {
        table: model.table.clone(),
        alias: ident("r")?,
    })
}

fn col(name: &str) -> Result<Col, InstallError> {
    Ok(Col {
        alias: ident("r")?,
        column: ident(name)?,
    })
}

fn link_table(field: &Field) -> Result<Ident, InstallError> {
    match &field.storage {
        Storage::Link(t) => Ok(t.clone()),
        _ => Err(InstallError::Record(format!(
            "{} has no link table",
            field.name
        ))),
    }
}

fn first_ints(rows: &[Vec<Option<Value>>]) -> Vec<i64> {
    rows.iter()
        .filter_map(|r| match r.first() {
            Some(Some(Value::Int(i))) => Some(*i),
            _ => None,
        })
        .collect()
}

/// A database refusal of shipped records: `ZN-M090` for an integrity error (class `23`), else
/// `ZN-M080`.
fn refused(model: &Model, keys: Vec<String>, step: &str) -> impl FnOnce(DbError) -> InstallError {
    let (model, step) = (model.id.clone(), step.to_owned());
    move |error| {
        // Money that does not fit its currency is refused data too (7.20 part 4).
        if error.sqlstate().is_some_and(|s| s.starts_with("23"))
            || matches!(error, DbError::Money { .. })
        {
            InstallError::DataRefused { model, keys, error }
        } else {
            InstallError::Db { step, error }
        }
    }
}

/// The JSON a record was shipped with, by field stable id.
fn by_stable(model: &Model, raw: &BTreeMap<String, Json>) -> Map<String, Json> {
    raw.iter()
        .filter_map(|(name, v)| {
            model
                .field(name)
                .map(|f| (f.key.stable_id.to_string(), v.clone()))
        })
        .collect()
}

/// Column fields to write with their values, `ref_many` fields with their current and wanted
/// targets, and the fields that wait for a delete job (by stable id).
type Decided<'f> = (
    Vec<(&'f Field, Option<Value>)>,
    Vec<(&'f Field, Vec<i64>, Vec<i64>)>,
    Vec<String>,
);

/// The rows to insert and, for each, its record and the fields that wait for a delete job.
type Drafts<'r> = (Vec<NewRow>, Vec<(&'r Record, Vec<String>)>);

/// What a shipped reference names.
enum Resolved {
    /// A record the tenant has.
    Found(i64),
    /// A record a delete job holds: still there, read as gone.
    Held,
    /// No record: never shipped, or the tenant deleted it.
    Gone,
}

/// A field's new value, references resolved.
enum Next {
    Column(Option<Value>),
    Links(Vec<i64>),
    /// A reference names a record a delete job holds (still there, read as gone): the field waits,
    /// neither written nor recorded as shipped, so the next run decides it once the job ends.
    Held,
}

/// The loading of one module's files in one transaction.
struct Load<'a> {
    c: &'a Context<'a>,
    tx: &'a Tx,
    module: &'a str,
    /// Modules a reference may name: this one and its `depends`.
    visible: Vec<&'a str>,
    index: HashMap<Key, Entry>,
    /// Ids of records that exist, per model, read on first need.
    alive: HashMap<ModelRef, HashSet<i64>>,
    /// Records read as gone that a delete job holds (`true`) or that are gone (`false`), each read
    /// once ([`Load::held`]).
    held: HashMap<(ModelRef, i64), bool>,
    seen: HashSet<Key>,
    effects: Effects<'a>,
    params: Json,
    report: Loaded,
    /// The records the load numbers before its commit (docs/decisions.md 7.17).
    numbering: Numbering,
    /// Whether references the records' own logic sets are checked against delete jobs
    /// ([`run`]'s `frozen_refs`).
    frozen_refs: bool,
    /// The tenant's today, once a create of the load read it for a series date
    /// ([`zn_logic::prepare`], docs/decisions.md 7.17 part 2).
    today: Option<Value>,
}

impl<'a> Load<'a> {
    fn new(
        c: &'a Context<'a>,
        tx: &'a Tx,
        module: &'a str,
        rows: Vec<Row>,
        (frozen_refs, had, kept): (bool, &'a Had, &Kept),
    ) -> Self {
        let params = params();
        // Settle pages as large as the install's recompute pages, halved past any limit
        // (docs/decisions.md 2.2 "Settle pages").
        let mut effects = Effects::new(tx, c.registry, c.plan, c.runtime, params.clone());
        effects.recompute_page(c.rows.get());
        effects.halving(Halving::Install);
        effects.keep_mixed(had, kept.clone());
        if frozen_refs {
            effects.frozen_refs();
        }
        let mut visible = vec![module];
        if let Some(m) = c.registry.module(module) {
            visible.extend(m.depends.iter().map(String::as_str));
        }
        let index = rows
            .into_iter()
            .map(|r| {
                (
                    (r.module, r.model, r.key),
                    Entry {
                        row: r.id,
                        kind: r.kind,
                        record: r.record,
                        shipped: r.shipped,
                        retired: r.retired,
                    },
                )
            })
            .collect();
        Self {
            c,
            tx,
            module,
            visible,
            index,
            alive: HashMap::new(),
            held: HashMap::new(),
            seen: HashSet::new(),
            effects,
            params,
            report: Loaded::default(),
            numbering: Numbering::default(),
            frozen_refs,
            today: None,
        }
    }

    /// Whether record `id` of `model` exists (the tenant may have deleted it).
    async fn exists(&mut self, model: &Model, id: i64) -> Result<bool, InstallError> {
        Ok(self.alive(model).await?.contains(&id))
    }

    /// The ids of `model`'s shipped records that exist, read once per model and kept current. A record
    /// a delete job is deleting reads as gone, so the load neither writes it nor points a new
    /// reference at it (docs/decisions.md 2.2 "Deletes too big for one request"): the check rides
    /// in this read, after the transaction's opening took its id.
    async fn alive(&mut self, model: &Model) -> Result<&mut HashSet<i64>, InstallError> {
        if !self.alive.contains_key(&model.handle()) {
            let known: Vec<Value> = self
                .index
                .iter()
                .filter(|((m, s, _), _)| *m == model.key.module && *s == model.key.stable_id)
                .map(|(_, e)| Value::Int(e.record))
                .collect();
            let found = self
                .tx
                .select(&Select {
                    tenant: self.tx.tenant(),
                    from: root(model)?,
                    columns: vec![col("id")?],
                    filter: Cond::And(vec![
                        Cond::In {
                            col: col("id")?,
                            values: known,
                            negated: false,
                        },
                        zn_sql::cascade::free_row(&model.table, col("id")?)
                            .map_err(|e| InstallError::Record(e.to_string()))?,
                    ]),
                    order: vec![],
                    limit: None,
                    offset: None,
                })
                .await
                .map_err(InstallError::db(format!("reading {}", model.id)))?;
            self.alive
                .insert(model.handle(), first_ints(&found).into_iter().collect());
        }
        Ok(self.alive.entry(model.handle()).or_default())
    }

    /// The record `r` names on `target`: `Found` if the tenant still has it, `Held` if a delete job
    /// holds it, else `Gone`.
    async fn resolve(&mut self, target: &Model, r: &KeyRef) -> Result<Resolved, InstallError> {
        let key = (r.module.clone(), target.key.stable_id, r.key.clone());
        let Some(record) = self.index.get(&key).map(|e| e.record) else {
            return Ok(Resolved::Gone);
        };
        if self.exists(target, record).await? {
            return Ok(Resolved::Found(record));
        }
        Ok(if self.held(target, record).await? {
            Resolved::Held
        } else {
            Resolved::Gone
        })
    }

    /// Whether record `id` of `target`, read as gone, is still there (a delete job holds it); one
    /// statement per record, only for a reference to a record that reads as gone.
    async fn held(&mut self, target: &Model, id: i64) -> Result<bool, InstallError> {
        let at = (target.handle(), id);
        if let Some(&held) = self.held.get(&at) {
            return Ok(held);
        }
        let held = self.still_there(target, id).await?;
        self.held.insert(at, held);
        Ok(held)
    }

    fn target(&self, field: &Field) -> Result<&'a Model, InstallError> {
        let registry = self.c.registry;
        field
            .target
            .and_then(|t| registry.get(t))
            .ok_or_else(|| InstallError::Record(format!("{} has no target", field.name)))
    }

    /// `value` of `field` with its references resolved; `None` when a reference names a record the
    /// tenant deleted and the field cannot be left empty.
    async fn next(&mut self, field: &Field, value: &Shipped) -> Result<Option<Next>, InstallError> {
        Ok(Some(match value {
            Shipped::Column(v) => Next::Column(v.clone()),
            Shipped::Ref(None) => Next::Column(None),
            Shipped::Ref(Some(r)) => {
                let target = self.target(field)?;
                match self.resolve(target, r).await? {
                    Resolved::Found(id) => Next::Column(Some(Value::Int(id))),
                    Resolved::Held => Next::Held,
                    Resolved::Gone if field.required => return Ok(None),
                    Resolved::Gone => Next::Column(None),
                }
            }
            Shipped::Links(rs) => {
                let target = self.target(field)?;
                let mut ids = Vec::with_capacity(rs.len());
                for r in rs {
                    match self.resolve(target, r).await? {
                        Resolved::Found(id) => ids.push(id),
                        Resolved::Held => return Ok(Some(Next::Held)),
                        Resolved::Gone => {}
                    }
                }
                Next::Links(ids)
            }
        }))
    }

    async fn file(&mut self, file: &File) -> Result<(), InstallError> {
        let registry = self.c.registry;
        let Some(model) = registry.model(&file.model) else {
            return Err(InstallError::Record(format!("no model {}", file.model)));
        };
        let mut pending: Vec<&Record> = Vec::new();
        for record in &file.records {
            let key = (
                self.module.to_owned(),
                model.key.stable_id,
                record.key.clone(),
            );
            self.seen.insert(key.clone());
            if self.index.contains_key(&key) {
                self.create(model, file, &pending).await?;
                pending.clear();
                self.reship(model, file, record, &key).await?;
                continue;
            }
            // A record referring to one still pending in this file waits for it to be inserted.
            let waits = record.values.iter().any(|(name, v)| {
                let points_here = model.field(name).and_then(|f| f.target) == Some(model.handle());
                let refs: Vec<&KeyRef> = match v {
                    Shipped::Ref(Some(r)) => vec![r],
                    Shipped::Links(rs) => rs.iter().collect(),
                    _ => vec![],
                };
                points_here
                    && refs
                        .iter()
                        .any(|r| r.module == self.module && pending.iter().any(|p| p.key == r.key))
            });
            if waits {
                self.create(model, file, &pending).await?;
                pending.clear();
            }
            pending.push(record);
        }
        self.create(model, file, &pending).await
    }

    /// The rows to insert for `records`, with their static defaults, the records they are for and,
    /// for each, the fields that wait for a delete job (by stable id: left empty and not recorded
    /// as shipped); a record whose required reference names a deleted record, or one a delete job
    /// holds, is skipped.
    async fn drafts<'r>(
        &mut self,
        model: &Model,
        records: &[&'r Record],
    ) -> Result<Drafts<'r>, InstallError> {
        let mut rows: Vec<NewRow> = Vec::with_capacity(records.len());
        let mut created: Vec<(&Record, Vec<String>)> = Vec::with_capacity(records.len());
        'record: for &record in records {
            let mut row = NewRow {
                values: BTreeMap::new(),
                links: BTreeMap::new(),
            };
            let mut waits = Vec::new();
            for (name, shipped) in &record.values {
                let Some(field) = model.field(name) else {
                    continue;
                };
                match self.next(field, shipped).await? {
                    Some(Next::Column(v)) => {
                        row.values.insert(name.clone(), v);
                    }
                    Some(Next::Links(ids)) => {
                        row.links.insert(name.clone(), ids);
                    }
                    Some(Next::Held) if field.required => {
                        tracing::info!(model = %model.id, key = %record.key, field = %name,
                            "a required reference names a record a delete job holds; not created yet");
                        self.report.skipped += 1;
                        self.report.waiting += 1;
                        continue 'record;
                    }
                    Some(Next::Held) => {
                        if field.column().is_some() {
                            row.values.insert(name.clone(), None);
                        }
                        waits.push(field.key.stable_id.to_string());
                        self.report.waiting += 1;
                    }
                    None => {
                        tracing::warn!(model = %model.id, key = %record.key, field = %name,
                            "a required reference names a record the tenant deleted; not created");
                        self.report.skipped += 1;
                        continue 'record;
                    }
                }
            }
            for f in model.fields() {
                if let (Some(default), None, Some(_)) = (&f.default, &f.compute, f.column())
                    && !row.values.contains_key(&f.name)
                {
                    let v = value::column(&f.kind, default).map_err(|e| {
                        InstallError::Record(format!("default of {}.{}: {e}", model.id, f.name))
                    })?;
                    row.values.insert(f.name.clone(), v);
                }
            }
            rows.push(row);
            created.push((record, waits));
        }
        Ok((rows, created))
    }

    /// Creates `records` (new keys) of `model` together.
    async fn create(
        &mut self,
        model: &Model,
        file: &File,
        records: &[&Record],
    ) -> Result<(), InstallError> {
        let (mut rows, created) = self.drafts(model, records).await?;
        if rows.is_empty() {
            return Ok(());
        }
        let create = Create {
            tx: self.tx,
            registry: self.c.registry,
            plan: self.c.plan,
            runtime: self.c.runtime,
            params: &self.params,
            jobs: false,
        };
        // What the drafts supplied, so the references the records' own logic sets are known.
        let supplied: Vec<BTreeSet<String>> = if self.frozen_refs {
            rows.iter()
                .map(|r| r.values.keys().cloned().collect())
                .collect()
        } else {
            Vec::new()
        };
        prepare(&create, model, &mut rows, &mut self.today)
            .await
            .map_err(limited(self.module))?;
        if self.frozen_refs {
            self.own_refs_free(model, &rows, &supplied).await?;
        }
        let (numbered, due, fills) = numbering_rows(model, &mut rows)?;
        let names: BTreeSet<&String> = rows.iter().flat_map(|r| r.values.keys()).collect();
        let mut columns = Vec::with_capacity(names.len());
        for name in &names {
            match model.field(name).and_then(Field::column) {
                Some(c) => columns.push(c.clone()),
                None => return Err(InstallError::Record(format!("{name} has no column"))),
            }
        }
        let values: Vec<Vec<Option<Value>>> = rows
            .iter()
            .map(|r| {
                names
                    .iter()
                    .map(|n| r.values.get(*n).cloned().flatten())
                    .collect()
            })
            .collect();
        let keys: Vec<String> = created.iter().map(|(r, _)| r.key.clone()).collect();
        let sent = values.iter().map(Vec::as_slice);
        let (money, _) = shipped_money(self.c.registry, model, &columns, sent, Write::Insert)?;
        let step = format!("creating the shipped {} records", model.id);
        let inserted = self
            .tx
            .insert_filling(
                &Insert {
                    tenant: self.tx.tenant(),
                    table: model.table.clone(),
                    alias: model.table.clone(),
                    columns,
                    computed: Vec::new(),
                    rows: values,
                    returning: vec![ident("id")?],
                    money,
                },
                &fills,
            )
            .await
            .map_err(refused(model, keys.clone(), &step))?;
        // In insert order: `Tx::insert` matches each returned row to its row by number.
        let ids = first_ints(&inserted);
        if ids.len() != rows.len() {
            return Err(InstallError::Record(
                "the insert returned another number of ids".into(),
            ));
        }
        note_created(&mut self.numbering, model, numbered, &due, &rows, &ids);
        for (row, &id) in rows.iter().zip(&ids) {
            for (name, targets) in &row.links {
                let Some(field) = model.field(name) else {
                    continue;
                };
                self.link(model, field, id, &[], targets, &keys).await?;
            }
        }
        self.alive(model).await?.extend(ids.iter().copied());
        self.record_created(model, file, &created, &ids).await?;
        self.effects
            .note(model.handle(), &ids, &Change::Created)
            .await?;
        self.report.created += ids.len() as u64;
        Ok(())
    }

    /// Records the shipments of the `created` records, inserted as `ids`, but for the fields that
    /// wait for a delete job.
    async fn record_created(
        &mut self,
        model: &Model,
        file: &File,
        created: &[(&Record, Vec<String>)],
        ids: &[i64],
    ) -> Result<(), InstallError> {
        let mut new = Vec::with_capacity(ids.len());
        for ((record, waits), &id) in created.iter().zip(ids) {
            let mut shipped = by_stable(model, &record.raw);
            for w in waits {
                shipped.remove(w);
            }
            new.push(New {
                module: self.module.to_owned(),
                model: model.key.stable_id,
                key: record.key.clone(),
                kind: file.kind,
                record: id,
                shipped: shipped.clone(),
            });
        }
        let entries = new.clone();
        store::insert(self.tx, new).await?;
        for n in entries {
            self.index.insert(
                (n.module, n.model, n.key),
                Entry {
                    // Never read: a key is shipped once per run (keys are unique per model) and a
                    // key seen in this run is not retired.
                    row: 0,
                    kind: n.kind,
                    record: n.record,
                    shipped: n.shipped,
                    retired: false,
                },
            );
        }
        Ok(())
    }

    /// Sets the links of `field` from `source` to `wanted`, given the `current` ones.
    async fn link(
        &self,
        model: &Model,
        field: &Field,
        source: i64,
        current: &[i64],
        wanted: &[i64],
        keys: &[String],
    ) -> Result<(), InstallError> {
        let table = link_table(field)?;
        let (s, t) = (ident(LINK_SOURCE)?, ident(LINK_TARGET)?);
        let step = format!("linking the shipped {} records", model.id);
        let gone: Vec<i64> = current
            .iter()
            .filter(|id| !wanted.contains(id))
            .copied()
            .collect();
        if !gone.is_empty() {
            self.tx
                .delete_links(&DeleteLinks {
                    tenant: self.tx.tenant(),
                    table: table.clone(),
                    source: s.clone(),
                    target: t.clone(),
                    source_id: source,
                    target_ids: gone,
                })
                .await
                .map_err(InstallError::db(&step))?;
        }
        let added: BTreeSet<i64> = wanted
            .iter()
            .filter(|id| !current.contains(id))
            .copied()
            .collect();
        if !added.is_empty() {
            self.tx
                .insert(&Insert {
                    tenant: self.tx.tenant(),
                    alias: table.clone(),
                    table,
                    columns: vec![s, t],
                    computed: Vec::new(),
                    rows: added
                        .into_iter()
                        .map(|id| vec![Some(Value::Int(source)), Some(Value::Int(id))])
                        .collect(),
                    returning: vec![],
                    money: Vec::new(),
                })
                .await
                .map_err(refused(model, keys.to_vec(), &step))?;
        }
        Ok(())
    }

    /// The current targets of `field` from `source`.
    async fn links_of(&self, field: &Field, source: i64) -> Result<Vec<i64>, InstallError> {
        let table = link_table(field)?;
        let rows = self
            .tx
            .select(&Select {
                tenant: self.tx.tenant(),
                from: TableRef {
                    table,
                    alias: ident("r")?,
                },
                columns: vec![col(LINK_TARGET)?],
                filter: Cond::Cmp {
                    col: col(LINK_SOURCE)?,
                    op: CmpOp::Eq,
                    value: Value::Int(source),
                },
                order: vec![],
                limit: None,
                offset: None,
            })
            .await
            .map_err(InstallError::db(format!(
                "reading the links of {}",
                field.name
            )))?;
        Ok(first_ints(&rows))
    }

    /// A key loaded before, shipped again: writes the fields whose shipment changed and that the
    /// tenant left as last shipped, and records the new shipment. A field the new shipment leaves
    /// out keeps its last shipped value as its baseline, so it can come back later.
    async fn reship(
        &mut self,
        model: &Model,
        file: &File,
        record: &Record,
        key: &Key,
    ) -> Result<(), InstallError> {
        let Some(entry) = self.index.get(key).cloned() else {
            return Ok(());
        };
        let mut shipped = entry.shipped.clone();
        shipped.extend(by_stable(model, &record.raw));
        if entry.shipped == shipped && !entry.retired && entry.kind == file.kind {
            return Ok(());
        }
        let changed: Vec<&Field> = record
            .values
            .keys()
            .filter_map(|name| model.field(name))
            .filter(|f| {
                let id = f.key.stable_id.to_string();
                entry.shipped.get(&id) != shipped.get(&id)
            })
            .collect();
        if !self.exists(model, entry.record).await? {
            if !changed.is_empty() {
                self.report.skipped += 1;
                // Still there, so a delete job holds it: the shipment stays unrecorded, so the next
                // run applies it if the job lets the record go.
                if self.still_there(model, entry.record).await? {
                    self.report.waiting += 1;
                    return Ok(());
                }
            }
        } else if !changed.is_empty() {
            // A field that waits for a delete job keeps its last recorded shipment, so the next run
            // sees it changed again.
            for w in self.update(model, record, &entry, &changed).await? {
                match entry.shipped.get(&w) {
                    Some(v) => shipped.insert(w, v.clone()),
                    None => shipped.remove(&w),
                };
            }
        }
        store::shipped_again(self.tx, entry.row, file.kind, shipped.clone()).await?;
        if let Some(e) = self.index.get_mut(key) {
            e.shipped = shipped;
            e.retired = false;
            e.kind = file.kind;
        }
        Ok(())
    }

    /// Whether record `id` of `model` still exists although [`Load::alive`] left it out (a delete
    /// job holds it). One statement, only for a shipped change to a record that reads as gone.
    async fn still_there(&self, model: &Model, id: i64) -> Result<bool, InstallError> {
        let found = self
            .tx
            .select(&Select {
                tenant: self.tx.tenant(),
                from: root(model)?,
                columns: vec![col("id")?],
                filter: Cond::In {
                    col: col("id")?,
                    values: vec![Value::Int(id)],
                    negated: false,
                },
                order: vec![],
                limit: Some(1),
                offset: None,
            })
            .await
            .map_err(InstallError::db(format!("reading {}", model.id)))?;
        Ok(!found.is_empty())
    }

    /// Writes the `changed` fields of `entry`'s record that the tenant left as last shipped; returns
    /// the fields that wait for a delete job (by stable id).
    async fn update(
        &mut self,
        model: &Model,
        record: &Record,
        entry: &Entry,
        changed: &[&Field],
    ) -> Result<Vec<String>, InstallError> {
        let id = entry.record;
        let columns: Vec<&Field> = changed
            .iter()
            .copied()
            .filter(|f| f.column().is_some())
            .collect();
        // The numbers of the series this update would move and what tells which series dates it
        // fills, read in the same statement.
        let moved = series_moved(model, &columns)?;
        let reads = fill_reads(model, &columns);
        let select = current_columns(&columns, &moved, &reads)?;
        // Held from this read on: what the tenant changes meanwhile is waited for and kept, and when others
        // read one of these fields by naming the record, so is every open record that names it
        // (docs/decisions.md 2.2 "Values read through references", #998).
        let lock = update_lock(self.c.plan, model, changed, &columns);
        let current = Select {
            tenant: self.tx.tenant(),
            from: root(model)?,
            columns: select,
            filter: Cond::Cmp {
                col: col("id")?,
                op: CmpOp::Eq,
                value: Value::Int(id),
            },
            order: vec![],
            limit: Some(1),
            offset: None,
        };
        let step = format!("reading the shipped {} records", model.id);
        let found = self
            .tx
            .select_for_update(&current, lock)
            .await
            .map_err(InstallError::db(step))?;
        let Some(current) = found.into_iter().next() else {
            return Ok(Vec::new());
        };
        let version = match current.first() {
            Some(Some(Value::Int(v))) => *v,
            _ => return Err(InstallError::Record(format!("{} has no version", model.id))),
        };
        let (mut writes, links, waits) = self
            .decide(record, entry, changed, &columns, &current)
            .await?;
        let numbers = current.get(1 + columns.len()..).unwrap_or_default();
        self.report.kept += keep_series(&mut writes, &moved, numbers);
        self.report.kept += keep_decimals(self.c.registry, model, &record.key, &mut writes);
        if writes.is_empty() && links.is_empty() {
            return Ok(waits);
        }
        let mut names: BTreeSet<String> = writes.iter().map(|(f, _)| f.name.clone()).collect();
        names.extend(links.iter().map(|(f, _, _)| f.name.clone()));
        names.extend(["version", "updated_at", "updated_by"].map(String::from));
        let olds = current
            .get(1 + columns.len() + moved.len()..)
            .unwrap_or_default();
        names.extend(filled(model, &writes, &reads, olds));
        let change = Change::Fields(names);
        self.effects
            .note(model.handle(), &[id], &change)
            .await
            .map_err(limited(self.module))?;
        let (cols, vals) = written_row(&writes, version)?;
        let keys = vec![record.key.clone()];
        let (money, deferred) = shipped_money(
            self.c.registry,
            model,
            &cols,
            [vals.as_slice()],
            Write::Update,
        )?;
        let step = format!("updating the shipped {} records", model.id);
        let fills = note_updated(&mut self.numbering, model, id, (&cols, &vals))?;
        let update = Update {
            tenant: self.tx.tenant(),
            from: root(model)?,
            columns: cols,
            computed: Vec::new(),
            rows: vec![(id, vals)],
            filter: Cond::True,
            old: Vec::new(),
            money,
        };
        self.tx
            .update_filling(&update, &fills)
            .await
            .map_err(refused(model, keys.clone(), &step))?;
        // A currency switch's computed re-fits wait for the load's settle (#940): its
        // `refit_left` judges each value the recomputes leave, refused as `ZN-M160`.
        let written: Vec<(i64, &[Option<Value>])> = update
            .rows
            .iter()
            .map(|(id, r)| (*id, r.as_slice()))
            .collect();
        self.effects
            .refit_update(model, &update.columns, &written, &deferred);
        for (field, now, next) in &links {
            self.link(model, field, id, now, next, &keys).await?;
        }
        self.effects
            .note(model.handle(), &[id], &change)
            .await
            .map_err(limited(self.module))?;
        self.report.updated += 1;
        Ok(waits)
    }

    /// Which `changed` fields to write: those whose record still holds the value last shipped
    /// (`current` holds `version` and then the `columns`). The others count as kept, but for those
    /// whose last or new shipment names a record a delete job holds: they wait (neither written nor
    /// counted) until the job ends.
    async fn decide<'f>(
        &mut self,
        record: &Record,
        entry: &Entry,
        changed: &[&'f Field],
        columns: &[&Field],
        current: &[Option<Value>],
    ) -> Result<Decided<'f>, InstallError> {
        let id = entry.record;
        let mut writes: Vec<(&Field, Option<Value>)> = Vec::new();
        let mut links: Vec<(&Field, Vec<i64>, Vec<i64>)> = Vec::new();
        let mut waits: Vec<String> = Vec::new();
        for &field in changed {
            let id_text = field.key.stable_id.to_string();
            let baseline = entry
                .shipped
                .get(&id_text)
                .cloned()
                .or_else(|| field.default.clone())
                .unwrap_or(Json::Null);
            let Ok(baseline) = value::shipped(&field.kind, &baseline, &self.visible) else {
                self.report.kept += 1;
                continue;
            };
            let Some(new) = record.values.get(&field.name) else {
                continue;
            };
            match (
                self.next(field, &baseline).await?,
                self.next(field, new).await?,
            ) {
                (Some(Next::Held), _) | (_, Some(Next::Held)) => {
                    self.report.waiting += 1;
                    waits.push(id_text);
                }
                (Some(Next::Column(was)), Some(Next::Column(next))) => {
                    let at = columns.iter().position(|f| f.name == field.name);
                    let now = at.and_then(|i| current.get(i + 1)).cloned().flatten();
                    // A number never changes (docs/decisions.md 7.17): the record keeps it.
                    if values::same(now.as_ref(), was.as_ref()) && field.sequence.is_none() {
                        writes.push((field, next));
                    } else {
                        self.report.kept += 1;
                    }
                }
                (Some(Next::Links(was)), Some(Next::Links(next))) => {
                    let now = self.links_of(field, id).await?;
                    let set = |v: &[i64]| v.iter().copied().collect::<BTreeSet<i64>>();
                    if set(&now) == set(&was) {
                        links.push((field, now, next));
                    } else {
                        self.report.kept += 1;
                    }
                }
                // The shipped value was a deleted record, or now names one: the tenant's value stays.
                _ => self.report.kept += 1,
            }
        }
        Ok((writes, links, waits))
    }

    /// Retires the keys of `kinds` this module loaded before that left its files.
    async fn retire(&mut self, kinds: &[Kind]) -> Result<(), InstallError> {
        let gone: Vec<i64> = self
            .index
            .iter()
            .filter(|(k, e)| {
                k.0 == self.module
                    && !e.retired
                    && kinds.contains(&e.kind)
                    && !self.seen.contains(*k)
            })
            .map(|(_, e)| e.row)
            .collect();
        store::retire(self.tx, &gone).await?;
        self.report.retired += gone.len() as u64;
        Ok(())
    }

    /// One line per broken constraint: model, key, constraint and message.
    fn describe(&self, broken: &[Broken]) -> Vec<String> {
        broken
            .iter()
            .map(|b| {
                let model = self.c.registry.get(b.model);
                let id = model.map_or("?", |m| m.id.as_str());
                let name = model
                    .and_then(|m| m.constraints.get(b.constraint))
                    .map_or("?", Constraint::name);
                let key = model
                    .and_then(|m| {
                        self.index.iter().find(|((module, s, _), e)| {
                            *module == m.key.module && *s == m.key.stable_id && e.record == b.id
                        })
                    })
                    .map_or_else(|| format!("record {}", b.id), |((_, _, k), _)| k.clone());
                format!("{id} {key}: breaks {name}: {}", b.message)
            })
            .collect()
    }
}

/// Loads `module`'s `files` for `tenant` in one transaction; returns what it did. With
/// `frozen_refs`, references its records' own logic sets are checked against delete jobs ([`run`]).
async fn load_module(
    c: &Context<'_>,
    tenant: TenantId,
    module: &str,
    files: &[&File],
    kinds: &[Kind],
    step: &str,
    from: (bool, &Had, &Kept),
) -> Result<(Loaded, Kept), InstallError> {
    let tx = c.db.begin(tenant).await.map_err(InstallError::db(step))?;
    let rows = store::read(&tx).await?;
    let live = rows
        .iter()
        .any(|r| r.module == module && !r.retired && kinds.contains(&r.kind));
    if files.is_empty() && !live {
        tx.rollback().await.map_err(InstallError::db(step))?;
        return Ok((Loaded::default(), from.2.clone()));
    }
    let mut load = Load::new(c, &tx, module, rows, from);
    for &file in files {
        load.file(file).await?;
    }
    load.retire(kinds).await?;
    let done = load.effects.settle().await;
    let broken = done.map_err(|fault| match fault {
        LogicFault::Budget { .. }
        | LogicFault::Db {
            error: DbError::AnswerMemory { .. },
            ..
        } => limited(module)(fault),
        other => settled(other, load.effects.stopped_at()),
    })?;
    if !broken.is_empty() {
        let lines = load.describe(&broken);
        drop(load);
        tx.rollback().await.map_err(InstallError::db(step))?;
        return Err(InstallError::DataBroken {
            module: module.to_owned(),
            broken: lines,
        });
    }
    let mut report = load.report;
    report.halvings = load.effects.halvings();
    let mixed = load.effects.kept_totals();
    let numbering = std::mem::take(&mut load.numbering);
    drop(load);
    // The draw goes last, after every lock the load took, and commits with it.
    if !numbering.is_empty() {
        tx.draw(&numbering.draw(tenant))
            .await
            .map_err(InstallError::db(step))?;
    }
    tx.commit().await.map_err(InstallError::db(step))?;
    Ok((report, mixed))
}

/// The error of a logic fault while loading `module`'s records: a batch over the logic input limit
/// (`ZN-L612`), or one its answer memory refuses (`ZN-S335`), depends on the tenant's own records
/// (the shipped records' computes and constraints read them), so it holds the tenant (`ZN-M089`)
/// like a broken constraint; any other fault stops the run.
fn limited(module: &str) -> impl FnOnce(LogicFault) -> InstallError + '_ {
    move |fault| {
        let line = match fault {
            LogicFault::Budget { .. } => fault.to_string(),
            LogicFault::Db {
                step,
                error: error @ DbError::AnswerMemory { .. },
            } => format!("{step}: {}", zn_logic::error::over_memory(&error)),
            other => return other.into(),
        };
        InstallError::DataBroken {
            module: module.to_owned(),
            broken: vec![line],
        }
    }
}

// ── Computed values the database refuses (SDK-12) ──

/// A failure of the data step's compute cascade: an integrity error (class `23`) writing the
/// computed values of a model (the cascade's step is `writing <model>`) is `ZN-M160`, which holds
/// the tenant, and so is a total whose rows mix currencies (`ZN-H871`) of a record the data
/// creates, the one `mixed` names; anything else as before.
fn settled(fault: LogicFault, mixed: Option<(&str, i64)>) -> InstallError {
    match fault {
        LogicFault::Db { step, error } if error.sqlstate().is_some_and(|s| s.starts_with("23")) => {
            InstallError::ComputeRefused(Box::new(crate::error::Refused {
                model: step.strip_prefix("writing ").unwrap_or(&step).to_owned(),
                rows: None,
                error: RefusedBy::Db(error),
            }))
        }
        LogicFault::Logic {
            module,
            function,
            error,
        } => match mixed {
            Some((model, id)) => InstallError::ComputeRefused(Box::new(crate::error::Refused {
                model: model.to_owned(),
                rows: Some((id, id)),
                error: RefusedBy::Mixed(error),
            })),
            None => InstallError::Logic {
                module,
                function,
                error,
            },
        },
        other => other.into(),
    }
}

// ── gapless numbering | docs/decisions.md 7.17 ──

/// The numbered fields of `model` for a create of `rows`: the rows due for each one's number (a
/// shipped number is kept, never drawn), and the series dates to fill on them.
#[allow(
    clippy::type_complexity,
    reason = "the three parts a create threads through its insert, named at the call"
)]
fn numbering_rows<'m>(
    model: &'m Model,
    rows: &mut [NewRow],
) -> Result<(Vec<(&'m Field, Numbered)>, Vec<Vec<bool>>, Vec<InsertFill>), InstallError> {
    let numbered = model.numbered().map_err(InstallError::Record)?;
    let mut due = Vec::with_capacity(numbered.len());
    let mut fills = Vec::new();
    for (field, n) in &numbered {
        let when = field.sequence_when();
        let (d, filled) = sequence::create_due(
            n,
            rows.len(),
            |r| when.and_then(|w| rows[r].values.get(w)),
            |r| matches!(rows[r].values.get(&field.name), Some(Some(_))),
            &mut fills,
        );
        if let (true, Some(date)) = (filled, field.sequence_date()) {
            for row in rows.iter_mut() {
                row.values.entry(date.to_owned()).or_insert(None);
            }
        }
        due.push(d);
    }
    Ok((numbered, due, fills))
}

/// Notes the created `ids` due for a number and the shipped numbers their rows keep.
fn note_created(
    numbering: &mut Numbering,
    model: &Model,
    numbered: Vec<(&Field, Numbered)>,
    due: &[Vec<bool>],
    rows: &[NewRow],
    ids: &[i64],
) {
    // A shipped number is trusted (the install is): kept, and no `sequence.explicit` record.
    for ((field, n), due) in numbered.into_iter().zip(due) {
        let given = |r: usize| {
            rows.get(r)
                .and_then(|r| r.values.get(&field.name)?.as_ref())
        };
        numbering.created(&model.table, n, (due, ids), given);
    }
}

/// Notes record `id` of `model` when an update writing `cols` to `vals` puts it at a `when` value,
/// and returns the fills of the series dates the update may make due.
fn note_updated(
    numbering: &mut Numbering,
    model: &Model,
    id: i64,
    (cols, vals): (&[Ident], &[Option<Value>]),
) -> Result<Vec<sequence::UpdateFill>, InstallError> {
    let numbered = model.numbered().map_err(InstallError::Record)?;
    for (_, n) in &numbered {
        if sequence::update_picks(n, cols, vals) {
            numbering.add(&model.table, n.clone(), &[id], Vec::new());
        }
    }
    Ok(sequence::update_fills(
        numbered.iter().map(|(_, n)| n),
        cols,
    ))
}

/// The numbered fields of `model` whose series an update of `columns` would move (it writes a scope
/// field or the series date).
fn series_moved(model: &Model, columns: &[&Field]) -> Result<Vec<Numbered>, InstallError> {
    let written: Vec<Ident> = columns.iter().filter_map(|f| f.column().cloned()).collect();
    Ok(model
        .numbered()
        .map_err(InstallError::Record)?
        .into_iter()
        .map(|(_, n)| n)
        .filter(|n| sequence::moves_series(n, &written))
        .collect())
}

/// Drops from `writes` every scope or series date write of a record already numbered in that
/// series (`numbers`: the record's value of each of `moved`, in order): a release never moves a
/// numbered record into another series (docs/decisions.md 7.17 part 4), so the tenant's value is
/// kept, as a value the tenant changed is. Answers how many writes it dropped.
fn keep_series(
    writes: &mut Vec<(&Field, Option<Value>)>,
    moved: &[Numbered],
    numbers: &[Option<Value>],
) -> u64 {
    let numbered: Vec<&Numbered> = moved
        .iter()
        .zip(numbers)
        .filter(|(_, number)| number.is_some())
        .map(|(n, _)| n)
        .collect();
    let mut dropped = 0;
    writes.retain(|(f, _)| {
        let shifts = f.column().is_some_and(|c| {
            numbered
                .iter()
                .any(|n| n.scope.contains(c) || n.date.as_ref() == Some(c))
        });
        dropped += u64::from(shifts);
        !shifts
    });
    dropped
}

/// What a shipped update reads of its record: `version`, the `columns` it may write, the numbers
/// of the `moved` series, then the fields `reads` ([`fill_reads`]).
fn current_columns(
    columns: &[&Field],
    moved: &[Numbered],
    reads: &[&Field],
) -> Result<Vec<Col>, InstallError> {
    let mut select = vec![col("version")?];
    let written = columns.iter().filter_map(|f| f.column());
    let numbers = moved.iter().map(|n| &n.column);
    let reads = reads.iter().filter_map(|f| f.column());
    for column in written.chain(numbers).chain(reads) {
        select.push(Col {
            alias: ident("r")?,
            column: column.clone(),
        });
    }
    Ok(select)
}

// ── references a created record's own logic sets | docs/decisions.md 2.2 "Deletes too big for one request" ──

impl Load<'_> {
    /// That no reference `prepare` set in `rows` of `model` (a function default or a stored compute:
    /// a column the draft did not supply, by `supplied`) points at a record a delete job is
    /// deleting, else [`InstallError::Frozen`]: the module rolls back and the walk passes the tenant
    /// over. A shipped reference was resolved already, a record being deleted read as gone. One
    /// statement per target model those references name, only for rows that have them.
    async fn own_refs_free(
        &self,
        model: &Model,
        rows: &[NewRow],
        supplied: &[BTreeSet<String>],
    ) -> Result<(), InstallError> {
        let mut targets: BTreeMap<ModelRef, BTreeSet<i64>> = BTreeMap::new();
        for (row, given) in rows.iter().zip(supplied) {
            for (name, value) in &row.values {
                let Some(Value::Int(id)) = value else {
                    continue;
                };
                let target = model
                    .field(name)
                    .filter(|f| !given.contains(name) && matches!(f.kind, FieldKind::Ref { .. }))
                    .and_then(|f| f.target);
                if let Some(target) = target {
                    targets.entry(target).or_default().insert(*id);
                }
            }
        }
        for (target, ids) in targets {
            let Some(target) = self.c.registry.get(target) else {
                return Err(InstallError::Record(format!("{} has no target", model.id)));
            };
            let ids: Vec<i64> = ids.into_iter().collect();
            let id = Col {
                alias: ident(ROOT_ALIAS)?,
                column: ident("id")?,
            };
            let free = zn_sql::cascade::free_row(&target.table, id)
                .map_err(|e| InstallError::Record(e.to_string()))?;
            if zn_logic::effects::frozen_now(self.tx, target, &ids, free).await? {
                return Err(InstallError::Frozen {
                    model: model.id.clone(),
                    target: target.id.clone(),
                    checked: vec![zn_logic::effects::Checked {
                        target: target.id.clone(),
                        table: target.table.clone(),
                        ids,
                    }],
                });
            }
        }
        Ok(())
    }
}

// ── Shipped money | docs/decisions.md 7.20 part 4 ──

/// The money fits of a shipped write of `columns` (`rows` in their order), then the re-fits that
/// wait for the load's settle: refused before any statement when a currency's decimals fall
/// outside 0 to 18 (`ZN-H872`), like any shipped value that breaks its checks. An update always
/// defers a computed amount's re-fit on a currency switch (#940): the load is install-time, and
/// nothing knows what its later records write, so the settle judges the value its recomputes
/// leave.
fn shipped_money<'r>(
    reg: &zn_engine::registry::Registry,
    model: &Model,
    columns: &[Ident],
    rows: impl IntoIterator<Item = &'r [Option<Value>]>,
    write: Write,
) -> Result<(Vec<zn_sql::query::Fit>, Vec<zn_sql::query::Fit>), InstallError> {
    if let Some(field) = rows
        .into_iter()
        .find_map(|row| zn_engine::money::decimals_outside(reg, model, columns, row))
    {
        return Err(InstallError::Data(vec![format!(
            "ZN-H872: {}.{} keeps decimals outside 0 to 18",
            model.id, field.name
        )]));
    }
    let fits = match write {
        Write::Insert => zn_engine::money::fits(reg, model, columns).map(|f| (f, Vec::new())),
        Write::Update => zn_engine::money::fits_deferring(reg, model, columns, write, |_| true),
    };
    fits.map_err(|e| InstallError::Value {
        model: model.id.clone(),
        field: String::new(),
        message: format!(
            "{}: the amounts cannot be fitted to their currency",
            e.code()
        ),
    })
}

/// Leaves out of `writes` the decimals of an existing currency record (key `key`), logged as
/// `ZN-H877`: changing them would re-cut every stored amount, which only the currency change job
/// does, so the tenant's value stays as it is. The number of fields kept (0 or 1).
fn keep_decimals(
    reg: &zn_engine::registry::Registry,
    model: &Model,
    key: &str,
    writes: &mut Vec<(&Field, Option<Value>)>,
) -> u64 {
    let Some(currency) = reg.currency().filter(|c| c.model == model.handle()) else {
        return 0;
    };
    let before = writes.len();
    writes.retain(|(f, _)| f.name != currency.decimals);
    if writes.len() == before {
        return 0;
    }
    tracing::warn!(
        code = "ZN-H877",
        model = %model.id,
        key,
        field = %currency.decimals,
        "shipped data changes the decimals of an existing currency; the record keeps its own"
    );
    1
}

/// The columns and values of a shipped update writing `writes` to a record at `version`: the
/// written column fields, then the next version, the time and no updating user.
fn written_row(
    writes: &[(&Field, Option<Value>)],
    version: i64,
) -> Result<(Vec<Ident>, Vec<Option<Value>>), InstallError> {
    let mut cols = Vec::with_capacity(writes.len() + 3);
    let mut vals = Vec::with_capacity(writes.len() + 3);
    for (field, v) in writes {
        if let Some(c) = field.column() {
            cols.push(c.clone());
            vals.push(v.clone());
        }
    }
    cols.extend([
        ident("version")?,
        ident("updated_at")?,
        ident("updated_by")?,
    ]);
    vals.extend([
        Some(Value::Int(version + 1)),
        Some(Value::Timestamp(now()?)),
        None,
    ]);
    Ok((cols, vals))
}

// ── the series dates a shipped update fills | docs/decisions.md 7.17 part 2, #1010 ──

/// The fields an update that may write `columns` reads to tell which series dates it fills
/// ([`DateFill::reads`]).
fn fill_reads<'m>(model: &'m Model, columns: &[&Field]) -> Vec<&'m Field> {
    let writes = |name: &str| columns.iter().any(|f| f.name == name);
    let fills: Vec<DateFill<'_>> = model.date_fills_of(writes).collect();
    DateFill::reads(&fills)
}

/// The names of the series dates an update writing `writes` fills with the tenant's today: those its
/// values make due ([`Model::date_fills`]) on a record [`DateFill::fills`] takes, `olds` holding the
/// record's value of each of `reads`, in order.
fn filled(
    model: &Model,
    writes: &[(&Field, Option<Value>)],
    reads: &[&Field],
    olds: &[Option<Value>],
) -> Vec<String> {
    let key = |name: &str| match writes.iter().find(|(f, _)| f.name == name) {
        Some((_, Some(Value::Text(key)))) => Some(key.as_str()),
        _ => None,
    };
    let unset = |field: &Field| {
        let mut read = reads.iter().zip(olds);
        read.any(|(f, old)| f.name == field.name && old.is_none())
    };
    model
        .date_fills(key)
        .filter(|fill| fill.fills(unset))
        .map(|fill| fill.date.name.clone())
        .collect()
}

/// The lock a shipped change of `changed` (`columns` those with a column) takes of its record: as the
/// request writers' ([`zn_logic::written_lock`]), the series dates it may fill counted as written.
fn update_lock(plan: &Plan, model: &Model, changed: &[&Field], columns: &[&Field]) -> RowLock {
    let writes = |name: &str| columns.iter().any(|f| f.name == name);
    let dates: Vec<&str> = model
        .date_fills_of(writes)
        .map(|fill| fill.date.name.as_str())
        .collect();
    let written = changed.iter().map(|f| f.name.as_str());
    let bumped = ["version", "updated_at", "updated_by"];
    let names = written.chain(bumped).chain(dates.iter().copied());
    zn_logic::written_lock(plan.read_through(model.handle(), names))
}
