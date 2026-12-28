//! Builds the [`Registry`] from manifests in install order. Lenient: anything that does not resolve is
//! reported (unless the per-manifest pass already reported its cause), left out and remembered as
//! broken, so one mistake yields one finding rather than a cascade.

use std::collections::{HashMap, HashSet};

use zn_sql::Ident;

use super::{Field, Model, ModelRef, Module, Origin, Registry, Storage, graph};
use crate::check::names::list;
use crate::check::{Finding, code};
use crate::manifest::{self, FieldKind, Manifest};
use crate::physical::{Catalog, FieldKey, ModelKey, SYSTEM_COLUMNS};

pub(super) struct Builder<'a> {
    pub(super) reg: Registry,
    pub(super) catalog: &'a Catalog,
    pub(super) findings: &'a mut Vec<Finding>,
    /// Direct dependencies per module: what a module may reference besides itself.
    pub(super) depends: HashMap<&'a str, HashSet<&'a str>>,
    pub(super) tables: HashMap<Ident, String>,
    /// Physical columns taken per table (system columns included) and link tables taken overall.
    pub(super) columns: HashMap<Ident, HashSet<String>>,
    pub(super) links: HashSet<Ident>,
    /// The first module that declared `principal`, valid or not.
    pub(super) principal_by: Option<String>,
}

pub(crate) fn build(
    manifests: &[Manifest],
    catalog: &Catalog,
    findings: &mut Vec<Finding>,
) -> Registry {
    let graph = graph::resolve(manifests, findings);
    let ordered: Vec<&Manifest> = graph
        .order
        .iter()
        .filter_map(|&i| manifests.get(i))
        .collect();
    let mut b = Builder {
        reg: Registry {
            inactive_bridges: graph.inactive_bridges,
            ..Registry::default()
        },
        catalog,
        findings,
        depends: ordered
            .iter()
            .map(|m| {
                let deps = m.module.depends.iter().map(String::as_str).collect();
                (m.module.name.as_str(), deps)
            })
            .collect(),
        tables: HashMap::new(),
        columns: HashMap::new(),
        links: HashSet::new(),
        principal_by: None,
    };
    for m in &ordered {
        b.reg
            .module_index
            .insert(m.module.name.clone(), b.reg.modules.len());
        b.reg.modules.push(Module {
            name: m.module.name.clone(),
            version: m.module.version.clone(),
            depends: m.module.depends.clone(),
            bridge: m.module.bridge,
            logic: m.logic.clone(),
            disabled: m.module.disabled.clone(),
        });
    }
    for m in &ordered {
        b.roles(m);
    }
    for m in &ordered {
        b.implies(m);
    }
    b.role_cycles();
    for m in &ordered {
        b.models(m);
    }
    for m in &ordered {
        b.fields(m);
    }
    for m in &ordered {
        b.disable(m);
    }
    for m in &ordered {
        b.security(m);
    }
    for m in &ordered {
        b.actions(m);
    }
    for m in &ordered {
        b.principal(m);
    }
    for m in &ordered {
        b.schedules(m);
    }
    for m in &ordered {
        b.mails(m);
    }
    for m in &ordered {
        b.mailboxes(m);
    }
    for m in &ordered {
        b.templates(m);
    }
    b.reg.view_types = crate::view_types::ViewTypes::framework();
    for m in &ordered {
        b.views(m);
    }
    b.reg.bases();
    b.reg.offer();
    b.reg.plan_keys(manifests);
    b.reg.resolve_currency();
    b.reg.privacy = super::privacy::build(&b.reg, b.findings);
    b.reg
}

pub(super) fn origin(module: &str, pointer: &str) -> Origin {
    Origin {
        module: module.to_owned(),
        pointer: pointer.to_owned(),
    }
}

impl Builder<'_> {
    /// A module sees its own items and those of the modules it lists in `depends`.
    pub(super) fn visible(&self, from: &str, owner: &str) -> bool {
        from == owner || self.depends.get(from).is_some_and(|d| d.contains(owner))
    }

    pub(super) fn visible_models(&self, from: &str) -> String {
        list(
            self.reg
                .models
                .iter()
                .filter(|m| self.visible(from, &m.key.module))
                .map(|m| m.id.as_str()),
        )
    }

    pub(super) fn resolve_model(
        &mut self,
        from: &str,
        id: &str,
        at: &str,
        unknown: &'static str,
        hidden: &'static str,
    ) -> Option<ModelRef> {
        if let Some(&r) = self.reg.model_index.get(id) {
            let owner = self.reg.models.get(r.0).map(|m| m.key.module.clone());
            if let Some(owner) = owner
                && !self.visible(from, &owner)
            {
                self.findings.push(
                    Finding::error(
                        hidden,
                        from,
                        at,
                        format!("model {id:?} belongs to {owner:?}, which is not in depends"),
                    )
                    .fix(format!("add {owner:?} to /module/depends")),
                );
                return None;
            }
            return Some(r);
        }
        // Only for a module the caller may see: otherwise the missing dependency is the first fix.
        let disabled_by = id.split_once(':').and_then(|(owner, _)| {
            if !self.visible(from, owner) {
                return None;
            }
            let file = manifest::model_file(owner, id)?;
            let module = self.reg.module(owner)?;
            module.disabled.contains(&file).then_some((owner, file))
        });
        if let Some((owner, file)) = disabled_by {
            self.findings.push(
                Finding::error(
                    code::DISABLED_MODEL,
                    from,
                    at,
                    format!("model {id:?} is switched off: {owner} disables {file}"),
                )
                .fix(format!(
                    "take {file} off disabled in {owner}'s module.ts, or stop referring to {id} while it is off"
                )),
            );
        } else if !self.reg.is_broken_model(id) {
            self.findings.push(
                Finding::error(unknown, from, at, format!("unknown model {id:?}"))
                    .fix(format!("use one of: {}", self.visible_models(from))),
            );
        }
        None
    }

    fn models(&mut self, m: &Manifest) {
        let module = m.module.name.as_str();
        for (i, model) in m.models.iter().enumerate() {
            let at = format!("/models/{i}");
            let key = ModelKey {
                module: module.to_owned(),
                stable_id: model.stable_id,
            };
            if let Some(&first) = self.reg.model_index.get(&model.id) {
                let owner = self.reg.get(first).map_or("", |m| m.origin.module.as_str());
                let finding = Finding::error(
                    code::DUPLICATE_MODEL,
                    module,
                    format!("{at}/id"),
                    format!("model {:?} is already declared by {owner:?}", model.id),
                )
                .fix("give the model its own id, or add fields to the existing one with an extension");
                self.findings.push(finding);
                continue;
            }
            if self.reg.key_index.contains_key(&key) {
                self.findings.push(
                    Finding::error(
                        code::DUPLICATE_MODEL_STABLE_ID,
                        module,
                        format!("{at}/stable_id"),
                        format!(
                            "stable id {} is used by two models of {module:?}",
                            model.stable_id
                        ),
                    )
                    .fix("regenerate schema.lock.json; stable ids are never shared or reused"),
                );
                self.reg.broken_models.insert(model.id.clone());
                continue;
            }
            let Ok(table) = self.catalog.table(&key, &model.id) else {
                self.reg.broken_models.insert(model.id.clone());
                continue;
            };
            if let Some(other) = self.tables.get(&table) {
                self.findings.push(
                    Finding::error(
                        code::TABLE_COLLISION,
                        module,
                        format!("{at}/id"),
                        format!("table {} is already the table of model {other:?}", table.as_str()),
                    )
                    .fix("rename the entity so its module and entity no longer join to the same table name"),
                );
                self.reg.broken_models.insert(model.id.clone());
                continue;
            }
            self.tables.insert(table.clone(), model.id.clone());
            let handle = ModelRef(self.reg.models.len());
            self.reg.model_index.insert(model.id.clone(), handle);
            self.reg.key_index.insert(key.clone(), handle);
            self.reg.models.push(Model {
                id: model.id.clone(),
                key,
                table,
                label: model.label.clone(),
                help: model.help.clone(),
                order: model.order.clone(),
                display: model.display.clone(),
                capabilities: model.capabilities.clone(),
                constraints: model.constraints.clone(),
                origin: origin(module, &at),
                actions: Vec::new(),
                follow: model.follow.clone(),
                person: model.person,
                retention: model.retention.clone(),
                handle,
                fields: Vec::new(),
                field_index: HashMap::new(),
                grants: Vec::new(),
                rules: Vec::new(),
                broken: HashSet::new(),
                keys: Vec::new(),
            });
        }
    }

    fn fields(&mut self, m: &Manifest) {
        let module = m.module.name.as_str();
        for (i, model) in m.models.iter().enumerate() {
            let Some(&owner) = self.reg.model_index.get(&model.id) else {
                continue;
            };
            if self.reg.get(owner).is_none_or(|o| {
                o.origin.module != module || o.origin.pointer != format!("/models/{i}")
            }) {
                continue; // a duplicate id, already reported
            }
            for (j, field) in model.fields.iter().enumerate() {
                self.field(module, owner, field, &format!("/models/{i}/fields/{j}"));
            }
        }
        for (e, ext) in m.extensions.iter().enumerate() {
            let at = format!("/extensions/{e}/target");
            if ext
                .target
                .split_once(':')
                .is_some_and(|(owner, _)| owner == module)
            {
                continue; // an extension of an own model, reported per manifest
            }
            let Some(target) = self.resolve_model(
                module,
                &ext.target,
                &at,
                code::EXTENSION_TARGET,
                code::EXTENSION_NOT_VISIBLE,
            ) else {
                continue;
            };
            for (j, field) in ext.fields.iter().enumerate() {
                self.field(
                    module,
                    target,
                    field,
                    &format!("/extensions/{e}/fields/{j}"),
                );
            }
        }
    }

    fn field(&mut self, module: &str, owner: ModelRef, field: &manifest::Field, at: &str) {
        let Some(model) = self.reg.get(owner) else {
            return;
        };
        let key = FieldKey {
            model: model.key.clone(),
            declared_by: module.to_owned(),
            stable_id: field.stable_id,
        };
        let table = model.table.clone();
        if self.clashes(module, owner, field, &key, at) {
            return;
        }
        let target = match &field.kind {
            FieldKind::Ref { target, .. }
            | FieldKind::RefMany { target }
            | FieldKind::Children { target, .. } => {
                let at = format!("{at}/type/target");
                let found = self.resolve_model(
                    module,
                    target,
                    &at,
                    code::UNKNOWN_TARGET,
                    code::TARGET_NOT_VISIBLE,
                );
                if found.is_none() {
                    self.mark_broken(owner, &field.name);
                    return;
                }
                found
            }
            _ => None,
        };
        let stored = field.compute.as_ref().is_none_or(|c| c.store);
        let storage = match (&field.kind, stored) {
            (FieldKind::Children { .. }, _) | (_, false) => Ok(Storage::Virtual),
            (FieldKind::RefMany { .. }, true) => self
                .catalog
                .link_table(&key, &table, &field.name)
                .map(Storage::Link),
            _ => self.catalog.field_column(&key, field).map(Storage::Column),
        };
        let Ok(storage) = storage else {
            self.mark_broken(owner, &field.name);
            return; // invalid name, reported per manifest
        };
        if let Some(taken) = self.physical_clash(&table, &storage) {
            self.findings.push(
                Finding::error(
                    code::COLUMN_COLLISION,
                    module,
                    format!("{at}/name"),
                    format!(
                        "field {:?} would be stored in {taken}, which is already used",
                        field.name
                    ),
                )
                .fix("rename the field; an installed field keeps its original physical name"),
            );
            self.mark_broken(owner, &field.name);
            return;
        }
        let resolved = Field {
            name: field.name.clone(),
            key,
            label: field.label.clone(),
            help: field.help.clone(),
            kind: field.kind.clone(),
            storage,
            target,
            required: field.required,
            readonly: field.readonly,
            index: field.index,
            pii: field.pii.unwrap_or(false),
            secret: field.secret,
            sensitive: field.sensitive,
            lookup: field.lookup,
            erase: field.erase.clone(),
            ai: field.ai,
            untrusted: field.untrusted,
            subject: field.subject.clone(),
            default: field.default.clone(),
            compute: field.compute.clone(),
            origin: origin(module, at),
            default_function: field.default_function.clone(),
            sequence: field.sequence.clone(),
        };
        if let Some(model) = self.reg.models.get_mut(owner.0) {
            model
                .field_index
                .insert(resolved.name.clone(), model.fields.len());
            model.fields.push(resolved);
        }
    }

    /// A name or stable id already taken on the model, or a system column name: reported (the last
    /// per manifest) and true.
    fn clashes(
        &mut self,
        module: &str,
        owner: ModelRef,
        field: &manifest::Field,
        key: &FieldKey,
        at: &str,
    ) -> bool {
        let Some(model) = self.reg.get(owner) else {
            return true;
        };
        if let Some(existing) = model.field(&field.name) {
            let by = existing.origin.module.clone();
            let names = list(model.fields.iter().map(|f| f.name.as_str()));
            self.findings.push(
                Finding::error(
                    code::DUPLICATE_FIELD,
                    module,
                    format!("{at}/name"),
                    format!(
                        "field {:?} already exists on {:?} (declared by {by:?})",
                        field.name, model.id
                    ),
                )
                .fix(format!("choose a name not taken by: {names}")),
            );
            return true;
        }
        if model.fields.iter().any(|f| f.key == *key) {
            self.findings.push(
                Finding::error(
                    code::DUPLICATE_FIELD_STABLE_ID,
                    module,
                    format!("{at}/stable_id"),
                    format!(
                        "stable id {} is used twice by {module:?} on {:?}",
                        field.stable_id, model.id
                    ),
                )
                .fix("regenerate schema.lock.json; stable ids are never shared or reused"),
            );
            self.mark_broken(owner, &field.name);
            return true;
        }
        if SYSTEM_COLUMNS.contains(&field.name.as_str()) {
            self.mark_broken(owner, &field.name);
            return true; // reported per manifest
        }
        false
    }

    /// Claim the column or link table of a field; the physical name already taken when it clashes.
    fn physical_clash(&mut self, table: &Ident, storage: &Storage) -> Option<String> {
        match storage {
            Storage::Column(column) => {
                let taken = self
                    .columns
                    .entry(table.clone())
                    .or_insert_with(|| SYSTEM_COLUMNS.iter().map(|c| (*c).to_owned()).collect());
                (!taken.insert(column.as_str().to_owned()))
                    .then(|| format!("column {}.{}", table.as_str(), column.as_str()))
            }
            Storage::Link(link) => {
                (!self.links.insert(link.clone())).then(|| format!("link table {}", link.as_str()))
            }
            Storage::Virtual => None,
        }
    }

    fn mark_broken(&mut self, owner: ModelRef, name: &str) {
        if let Some(model) = self.reg.models.get_mut(owner.0) {
            model.broken.insert(name.to_owned());
        }
    }
}
