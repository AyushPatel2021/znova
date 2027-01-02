//! The planner's state and the model-level pass: tables to create and models renamed. Other passes:
//! `field.rs` and `diff.rs` (fields), `retire.rs` (vanished models and fields), `constraint.rs`
//! (unique constraints), `names.rs` (physical names and collisions).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use zn_engine::check::{Finding, Severity};
use zn_engine::manifest::{Constraint, Manifest};
use zn_engine::physical::{Catalog, FieldKey, LINK_TARGET, ModelKey, ObjectKind, object_name};
use zn_sql::Ident;
use zn_sql::ddl::{AppRole, CommentOn, CreateTable, DdlOp, Generated, PrimaryKey, TENANT_COLUMN};

use crate::code;
use crate::column::{Storage, storage, system_columns};
use crate::inventory::{FieldEntry, Inventory, ModelEntry};
use crate::loose::Loose;
use crate::modules::{Modules, Recorded};
use crate::plan::{
    Bridges, CatalogChange, Ids, LOCK_TIMEOUT_MS, PathIndex, Plan, PlanError, PlanInput, Retired,
    Risk, Stage, Step,
};

pub(crate) struct Planner<'a> {
    pub catalog: &'a Catalog,
    pub retired: &'a Retired,
    pub app_role: &'a AppRole,
    /// The active modules as installed, and as they are to be.
    pub old: Inventory<'a>,
    pub new: Inventory<'a>,
    /// What the database keeps of the bridges that wait: planned by nothing, its names taken.
    pub held: Inventory<'a>,
    pub modules: &'a Modules,
    pub steps: Vec<Step>,
    pub changes: Vec<CatalogChange>,
    pub findings: Vec<Finding>,
    /// Physical table of every model, installed or new.
    pub tables: HashMap<ModelKey, Ident>,
    /// Physical column (or link table) of every stored field, installed or new.
    pub columns: HashMap<FieldKey, Ident>,
    /// Tables created by this plan: work on them is R0, nothing reads them yet.
    pub new_tables: HashSet<Ident>,
    /// Tables of new models, filled with their owner's columns before they are emitted.
    pub pending: BTreeMap<ModelKey, CreateTable>,
    /// Who holds each name of the shared Postgres namespace (tables, indexes, keys, sequences).
    pub relations: HashMap<Ident, String>,
    /// Who holds each column of each table.
    pub taken_columns: HashMap<Ident, HashMap<Ident, String>>,
    /// The manifests to install, the waiting bridges among them: for the dev builds the plan names.
    pub target: &'a [Manifest],
    /// The indexes for declared paths installed; `None` plans none (`PlanInput::path_indexes`).
    pub path_indexes: Option<&'a BTreeSet<PathIndex>>,
    /// The ones the release planned again recorded (`PlanInput::path_indexes_recorded`).
    pub path_indexes_recorded: Option<&'a BTreeSet<PathIndex>>,
    /// `file` fields as handles (`PlanInput::older_files`).
    pub older_files: bool,
    /// The installed numbered fields hold their unique index (`PlanInput::numbered_held`).
    pub numbered_held: bool,
    /// How id columns are made (`PlanInput::ids`).
    pub ids: Ids,
    /// The loose columns (`PlanInput::loose`), and the ones this plan adds.
    pub loose: BTreeMap<FieldKey, Loose>,
    /// Unwanted path indexes stay (`PlanInput::keep_path_indexes`).
    pub keep_path_indexes: bool,
}

pub(crate) fn plan(input: &PlanInput<'_>) -> Result<Plan, PlanError> {
    let modules = match input.bridges {
        Bridges::Judged(held) => {
            let installed = input.installed;
            crate::modules::modules(input.target, &Recorded { installed, held })
        }
        Bridges::AsListed => Modules::as_listed(input.target, input.installed),
    };
    let (old, old_findings) = Inventory::build(modules.before());
    let (new, new_findings) = Inventory::build(modules.active());
    // The held ones extend models of the installed ones, so they are read together. What is wrong
    // with one of them is no finding of this plan: it is planned when it returns.
    let installed = [modules.before(), modules.kept()].concat();
    let (held, _) = Inventory::build(&installed);
    let mut planner = Planner {
        catalog: input.catalog,
        retired: input.retired,
        app_role: input.app_role,
        old,
        new,
        held: held.only(modules.kept()),
        modules: &modules,
        steps: Vec::new(),
        changes: Vec::new(),
        findings: Vec::new(),
        tables: HashMap::new(),
        columns: HashMap::new(),
        new_tables: HashSet::new(),
        pending: BTreeMap::new(),
        relations: HashMap::new(),
        taken_columns: HashMap::new(),
        target: input.target,
        path_indexes: input.path_indexes,
        path_indexes_recorded: input.path_indexes_recorded,
        older_files: input.older_files,
        numbered_held: input.numbered_held,
        ids: input.ids,
        loose: input
            .loose
            .iter()
            .map(|l| (l.field.clone(), l.clone()))
            .collect(),
        keep_path_indexes: input.keep_path_indexes,
    };
    planner
        .findings
        .extend(old_findings.into_iter().map(|mut f| {
            f.message = format!("installed manifest: {}", f.message);
            f
        }));
    planner.findings.extend(new_findings);
    planner.reserve_installed();
    planner.reserve_path_indexes();
    planner.models();
    planner.fields();
    planner.held_bridges();
    planner.constraints();
    planner.path_indexes();
    planner.sequences();
    planner.ids_always();
    planner.finish()
}

impl Planner<'_> {
    /// Records the physical names the installed state already uses, the held bridges' too.
    fn reserve_installed(&mut self) {
        let models: Vec<_> = self
            .old
            .models
            .iter()
            .chain(&self.held.models)
            .map(|(k, e)| (k.clone(), *e))
            .collect();
        for (key, entry) in models {
            let resolved = self.catalog.table(&key, &entry.model.id);
            let what = format!("installed model {}", entry.model.id);
            let Some(table) = self.ident(resolved, entry.module, &entry.pointer(), &what) else {
                continue;
            };
            if let Some((pk, seq)) = self.table_objects(&table, entry.module, &entry.pointer()) {
                self.reserve_relation(pk, format!("the primary key of {what}"));
                self.reserve_relation(seq, format!("the id sequence of {what}"));
            }
            for constraint in &entry.model.constraints {
                if let Constraint::Unique { name, .. } = constraint
                    && let Ok(index) = object_name(&table, name, ObjectKind::Unique)
                {
                    self.reserve_relation(index, format!("unique constraint {name} of {what}"));
                }
            }
            self.reserve_relation(table.clone(), what);
            self.reserve_system_columns(&table);
            self.tables.insert(key, table);
        }
        let fields: Vec<(FieldKey, FieldEntry<'_>)> = self
            .old
            .fields
            .iter()
            .chain(&self.held.fields)
            .map(|(k, e)| (k.clone(), e.clone()))
            .collect();
        for (key, entry) in fields {
            let Some(table) = self.tables.get(&key.model).cloned() else {
                continue;
            };
            let what = format!("installed field {}", entry.field.name);
            let (module, pointer) = (key.declared_by.clone(), entry.pointer.clone());
            match storage(entry.field) {
                Storage::None => {}
                Storage::Column(_) => {
                    let resolved = self.stored_column(&key, entry.field);
                    let Some(col) = self.ident(resolved, &module, &pointer, &what) else {
                        continue;
                    };
                    if self.indexed(entry.field)
                        && let Ok(index) = object_name(&table, col.as_str(), ObjectKind::Index)
                    {
                        self.reserve_relation(index, format!("the index of {what}"));
                    }
                    // A numbered field's unique index, when the state says it is built (#573);
                    // otherwise `sequences` claims the name as it plans the index.
                    if self.numbers_held(&key)
                        && entry.field.sequence.is_some()
                        && let Ok(index) = object_name(&table, col.as_str(), ObjectKind::Unique)
                    {
                        self.reserve_relation(index, format!("the numbers of {what}"));
                    }
                    self.reserve_column(&table, col.clone(), what);
                    self.columns.insert(key, col);
                }
                Storage::Link { .. } => {
                    let resolved = self.catalog.link_table(&key, &table, &entry.field.name);
                    let Some(link) = self.ident(resolved, &module, &pointer, &what) else {
                        continue;
                    };
                    if let Some(pk) = self.link_key(&link, &module, &pointer) {
                        self.reserve_relation(pk, format!("the primary key of {what}"));
                    }
                    if let Ok(index) = object_name(&link, LINK_TARGET, ObjectKind::Index) {
                        self.reserve_relation(index, format!("the target index of {what}"));
                    }
                    self.reserve_relation(link.clone(), what);
                    self.columns.insert(key, link);
                }
            }
        }
    }

    fn models(&mut self) {
        let models: Vec<_> = self
            .new
            .models
            .iter()
            .map(|(k, e)| (k.clone(), *e))
            .collect();
        for (key, entry) in models {
            if !self.no_separator(
                &entry.model.id,
                entry.module,
                &format!("{}/id", entry.pointer()),
            ) {
                continue;
            }
            if self.retired.models.contains(&key) {
                self.findings.push(code::error(
                    code::RETIRED_REUSED,
                    entry.module,
                    &format!("{}/stable_id", entry.pointer()),
                    format!(
                        "model {} uses retired stable id {}",
                        entry.model.id, key.stable_id
                    ),
                    Some(
                        "take a new id from schema.lock.json; retired ids are never reused".into(),
                    ),
                ));
            } else if let Some(old) = self.old.models.get(&key).copied() {
                self.existing_model(key, old, entry);
            } else {
                self.new_model(key, entry);
            }
        }
        self.retire_models();
    }

    fn existing_model(&mut self, key: ModelKey, old: ModelEntry<'_>, entry: ModelEntry<'_>) {
        let model = entry.model;
        if old.model.help != model.help
            && let Some(table) = self.tables.get(&key).cloned()
        {
            let on = CommentOn::Table(table.clone());
            self.comment(
                on,
                &table,
                &model.help,
                entry.module,
                &entry.pointer(),
                &model.id,
            );
        }
        if old.model.id != model.id {
            self.changes.push(CatalogChange::RenameModel {
                model: key,
                from: old.model.id.clone(),
                to: model.id.clone(),
            });
        }
    }

    fn new_model(&mut self, key: ModelKey, entry: ModelEntry<'_>) {
        let model = entry.model;
        let pointer = entry.pointer();
        let resolved = self.catalog.table(&key, &model.id);
        let Some(table) = self.ident(resolved, entry.module, &pointer, "table") else {
            return;
        };
        let what = format!("model {}", model.id);
        let Some((pk, seq)) = self.take_model_table(&table, &what, entry.module, &pointer) else {
            return;
        };
        let columns = match system_columns(seq, self.ids.generated()) {
            Ok(columns) => columns,
            Err(message) => return self.invalid_name(message, entry.module, &pointer),
        };
        let (Some(tenant), Some(id)) = (
            self.ident(
                Ident::new(TENANT_COLUMN),
                entry.module,
                &pointer,
                "tenant column",
            ),
            self.ident(Ident::new("id"), entry.module, &pointer, "id column"),
        ) else {
            return;
        };
        self.tables.insert(key.clone(), table.clone());
        self.new_tables.insert(table.clone());
        self.changes.push(CatalogChange::AddTable {
            model: key.clone(),
            table: table.clone(),
        });
        let create = CreateTable {
            table: table.clone(),
            columns,
            primary_key: PrimaryKey {
                name: pk,
                columns: vec![tenant, id],
            },
            checks: Vec::new(),
            app_role: self.app_role.clone(),
        };
        self.pending.insert(key, create);
        let on = CommentOn::Table(table.clone());
        self.comment(on, &table, &model.help, entry.module, &pointer, &model.id);
    }

    /// Emits the pending tables ahead of every other step (model tables before link tables), sorts
    /// the steps by stage, or refuses the plan.
    fn finish(mut self) -> Result<Plan, PlanError> {
        let pending = std::mem::take(&mut self.pending);
        let others = std::mem::take(&mut self.steps);
        for (key, create) in pending {
            let subject = self
                .new
                .models
                .get(&key)
                .map_or_else(String::new, |e| e.model.id.clone());
            let table = create.table.clone();
            self.step(
                Stage::CreateTable,
                &table,
                DdlOp::CreateTable(create),
                &subject,
                "new model",
            );
        }
        self.steps.extend(others);
        self.steps.sort_by_key(|s| s.stage);
        if self.findings.iter().any(|f| f.severity == Severity::Error) {
            return Err(PlanError {
                findings: self.findings,
            });
        }
        let loose = self.loose_after();
        Ok(Plan {
            loose,
            lock_timeout_ms: LOCK_TIMEOUT_MS,
            steps: self.steps,
            catalog: self.changes,
            warnings: self.findings,
            disabled: crate::dev_builds(self.target),
        })
    }

    /// Adds a step; its risk is R0 on a table this plan creates, else what the stage costs.
    pub fn step(&mut self, stage: Stage, table: &Ident, op: DdlOp, subject: &str, reason: &str) {
        let risk = if self.new_tables.contains(table) {
            Risk::R0
        } else {
            match stage {
                Stage::Validate | Stage::Index | Stage::DropIndex | Stage::DropUnboundIndex => {
                    Risk::R1
                }
                _ => Risk::R0,
            }
        };
        self.steps.push(Step {
            op,
            stage,
            phase: stage.phase(),
            risk,
            subject: subject.to_owned(),
            reason: reason.to_owned(),
        });
    }

    /// A comment step with `help`, or nothing when `help` is empty.
    pub fn comment(
        &mut self,
        on: CommentOn,
        table: &Ident,
        help: &str,
        module: &str,
        pointer: &str,
        subject: &str,
    ) {
        if help.is_empty() {
            return;
        }
        let Some(text) = self.text(help, module, pointer) else {
            return;
        };
        self.step(
            Stage::Comment,
            table,
            DdlOp::Comment { on, text },
            subject,
            "help text",
        );
    }
}

// ── ids generated always | docs/decisions.md 5 "Ids generated always" (#754) ──

impl Ids {
    /// How a table this plan creates makes its id.
    pub(crate) fn generated(self) -> Generated {
        match self {
            Self::Older => Generated::ByDefault,
            Self::Adopt | Self::Held => Generated::Always,
        }
    }
}

impl Planner<'_> {
    /// Under [`Ids::Adopt`], one [`DdlOp::IdentityAlways`] step per installed model (in stable key
    /// order): its table's id made generated always, bounded at 2^53-1. Metadata only, R0,
    /// idempotent. Every installed model but one an earlier release retired: also one whose file is
    /// disabled (kept as installed, so once enabled again it writes rows under a release that says
    /// its ids are always), one of a bridge that waits (the same) and one this plan retires (harmless,
    /// its table stays). A model retired
    /// before and link tables get none: nothing writes a row there (a link table has no id).
    fn ids_always(&mut self) {
        if self.ids != Ids::Adopt {
            return;
        }
        let installed: Vec<(Ident, String)> = self
            .old
            .models
            .iter()
            .chain(&self.held.models)
            .filter(|(key, _)| !self.retired.models.contains(*key))
            .filter_map(|(key, entry)| {
                let table = self.tables.get(key)?;
                Some((table.clone(), entry.model.id.clone()))
            })
            .collect();
        let Some(id) = self.ident(Ident::new("id"), "", "", "id column") else {
            return;
        };
        for (table, subject) in installed {
            let op = DdlOp::IdentityAlways {
                table: table.clone(),
                column: id.clone(),
            };
            self.step(
                Stage::IdsAlways,
                &table,
                op,
                &subject,
                "id generated always",
            );
        }
    }
}
