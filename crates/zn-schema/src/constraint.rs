//! Model constraints: unique constraints become unique indexes on `(tenant_id, columns...)`; check
//! constraints wait for the filter compiler.

use zn_engine::manifest::{Constraint, Model};
use zn_engine::physical::{FieldKey, ModelKey, ObjectKind, object_name};
use zn_sql::Ident;
use zn_sql::ddl::{DdlOp, Index, IndexFilter, PartialIndex, TENANT_COLUMN};

use crate::code;
use crate::column::{Storage, storage};
use crate::inventory::Inventory;
use crate::plan::Stage;
use crate::planner::Planner;

impl Planner<'_> {
    pub(crate) fn constraints(&mut self) {
        let models: Vec<_> = self
            .new
            .models
            .iter()
            .map(|(k, e)| (k.clone(), *e))
            .collect();
        for (key, entry) in models {
            let Some(table) = self.tables.get(&key).cloned() else {
                continue;
            };
            let pointer = entry.pointer();
            let old = self.old.models.get(&key).map(|e| e.model);
            for (index, constraint) in entry.model.constraints.iter().enumerate() {
                let at = format!("{pointer}/constraints/{index}");
                match constraint {
                    // The same predicate `zn check` uses (`ZN-E335`), so the two never drift.
                    Constraint::Check { name, .. } if !constraint.planner_renders() => {
                        self.findings.push(code::error(
                            code::CHECK_UNSUPPORTED,
                            entry.module,
                            &at,
                            format!(
                                "check constraint {name} on {} cannot be planned yet",
                                entry.model.id
                            ),
                            Some(zn_engine::manifest::CHECK_UNPLANNED_FIX.into()),
                        ));
                    }
                    // Logic and caller checks are judged on write; nothing in the schema (risk R0,
                    // decisions 2.2 "Caller checks"; a check the planner renders would be planned here).
                    Constraint::Logic { .. }
                    | Constraint::Caller { .. }
                    | Constraint::Check { .. } => {}
                    Constraint::Unique { name, fields, .. } => {
                        let Some(columns) = self.unique_columns(&key, fields, entry.module, &at)
                        else {
                            continue;
                        };
                        let resolved = object_name(&table, name, ObjectKind::Unique);
                        let Some(index_name) =
                            self.ident(resolved, entry.module, &at, "unique constraint")
                        else {
                            continue;
                        };
                        match old.and_then(|m| unique_fields(m, name)) {
                            Some(old_fields) => {
                                if resolve(&self.old, &self.columns, &key, old_fields).as_ref()
                                    != Some(&columns)
                                {
                                    self.findings.push(code::error(
                                        code::UNIQUE_CHANGED,
                                        entry.module,
                                        &at,
                                        format!("unique constraint {name} on {} changes its fields", entry.model.id),
                                        Some("give the new constraint a new name; the old one is dropped".into()),
                                    ));
                                }
                            }
                            None => self.unique_index(
                                &table,
                                index_name,
                                columns,
                                entry.module,
                                &at,
                                &entry.model.id,
                            ),
                        }
                    }
                }
            }
            if let Some(old) = old {
                self.dropped_uniques(&table, old, entry.model, entry.module, &pointer);
            }
        }
    }

    fn unique_index(
        &mut self,
        table: &Ident,
        name: Ident,
        columns: Vec<Ident>,
        module: &str,
        at: &str,
        subject: &str,
    ) {
        let Some(tenant) = self.ident(Ident::new(TENANT_COLUMN), module, at, "tenant column")
        else {
            return;
        };
        let what = format!("unique constraint {} of {subject}", name.as_str());
        if !self.take_relation(&name, what, module, at) {
            return;
        }
        let mut all = vec![tenant];
        all.extend(columns);
        let op = DdlOp::CreateIndex(Index {
            name,
            table: table.clone(),
            columns: all,
            unique: true,
            desc_nulls_last: Vec::new(),
        });
        self.step(Stage::Index, table, op, subject, "new unique constraint");
    }

    fn dropped_uniques(
        &mut self,
        table: &Ident,
        old: &Model,
        new: &Model,
        module: &str,
        pointer: &str,
    ) {
        for constraint in &old.constraints {
            let Constraint::Unique { name, .. } = constraint else {
                continue;
            };
            if unique_fields(new, name).is_some() {
                continue;
            }
            let resolved = object_name(table, name, ObjectKind::Unique);
            if let Some(index) = self.ident(resolved, module, pointer, "unique constraint") {
                let op = DdlOp::DropIndex { name: index };
                self.step(
                    Stage::DropIndex,
                    table,
                    op,
                    &new.id,
                    "unique constraint removed",
                );
            }
        }
    }

    /// The columns of the owner's fields `names`, or `None` after an `M004` finding.
    fn unique_columns(
        &mut self,
        model: &ModelKey,
        names: &[String],
        module: &str,
        at: &str,
    ) -> Option<Vec<Ident>> {
        let columns = resolve(&self.new, &self.columns, model, names);
        if columns.is_none() {
            let known: Vec<&str> = self
                .new
                .fields_of(model)
                .filter(|(k, e)| {
                    k.declared_by == model.module && matches!(storage(e.field), Storage::Column(_))
                })
                .map(|(_, e)| e.field.name.as_str())
                .collect();
            self.findings.push(code::error(
                code::UNIQUE_FIELD,
                module,
                &format!("{at}/fields"),
                format!(
                    "unique constraint lists a field that is unknown or has no column: {}",
                    names.join(", ")
                ),
                Some(format!(
                    "use fields stored on this model: {}",
                    known.join(", ")
                )),
            ));
        }
        columns
    }
}

fn unique_fields<'m>(model: &'m Model, name: &str) -> Option<&'m [String]> {
    model.constraints.iter().find_map(|c| match c {
        Constraint::Unique {
            name: n, fields, ..
        } if n == name => Some(fields.as_slice()),
        _ => None,
    })
}

/// Physical columns of the owner's stored fields `names` in `inventory`; `None` if any is missing.
fn resolve(
    inventory: &Inventory<'_>,
    columns: &std::collections::HashMap<FieldKey, Ident>,
    model: &ModelKey,
    names: &[String],
) -> Option<Vec<Ident>> {
    names
        .iter()
        .map(|name| {
            let (key, entry) = inventory.own_field(model, name)?;
            matches!(storage(entry.field), Storage::Column(_))
                .then(|| columns.get(key).cloned())
                .flatten()
        })
        .collect()
}

// ── gapless numbering | docs/decisions.md 7.17 part 4 ──
impl Planner<'_> {
    /// Whether the installed numbered field `key` is known to hold its unique index. Not when its
    /// module waited until now: the release that built the missing ones (#573) planned nothing of it.
    pub(crate) fn numbers_held(&self, key: &FieldKey) -> bool {
        self.numbered_held && self.modules.returning(&key.declared_by).is_none()
    }

    /// The unique index of every new numbered field: `(tenant_id, scope columns..., column)
    /// NULLS NOT DISTINCT WHERE column IS NOT NULL`, built concurrently, whole through the trash. A
    /// field installed numbered keeps the index it was installed with, unless the state does not
    /// say the installed ones hold theirs ([`Planner::numbers_held`], #573): then each installed numbered
    /// field of the target gets the same step, which the executor skips where the index is built
    /// and valid. Gaining or losing a sequence on an installed field is refused (`ZN-H818`,
    /// `diff.rs`).
    pub(crate) fn sequences(&mut self) {
        let fields: Vec<_> = self
            .new
            .fields
            .iter()
            .filter(|(key, e)| {
                e.field.sequence.is_some()
                    && (!self.numbers_held(key) || !self.old.fields.contains_key(*key))
            })
            .map(|(k, e)| (k.clone(), e.clone()))
            .collect();
        for (key, entry) in fields {
            let Some(seq) = &entry.field.sequence else {
                continue;
            };
            let (Some(table), Some(col)) = (
                self.tables.get(&key.model).cloned(),
                self.columns.get(&key).cloned(),
            ) else {
                continue;
            };
            let at = format!("{}/sequence", entry.pointer);
            let scope: Option<Vec<Ident>> = seq
                .scope
                .iter()
                .map(|name| {
                    self.new
                        .fields_of(&key.model)
                        .find(|(_, e)| e.field.name == *name)
                        .and_then(|(k, _)| self.columns.get(k).cloned())
                })
                .collect();
            // A scope field without a column is the check's finding (`ZN-E433`), never planned.
            let Some(scope) = scope else {
                continue;
            };
            let module = key.declared_by.clone();
            let resolved = object_name(&table, col.as_str(), ObjectKind::Unique);
            let Some(name) = self.ident(resolved, &module, &at, "sequence index") else {
                continue;
            };
            let Some(tenant) = self.ident(Ident::new(TENANT_COLUMN), &module, &at, "tenant column")
            else {
                continue;
            };
            // An installed field's step names its model, which a duplicate found by the build
            // reports (`ZN-H819`); a new field's keeps the subject its plans always had.
            let installed = self.old.fields.contains_key(&key);
            let (subject, reason) = match self.new.models.get(&key.model) {
                Some(model) if installed => (
                    format!("{}.{}", model.model.id, entry.field.name),
                    "installed numbered field: its unique index where missing",
                ),
                _ => (
                    format!("the numbers of {}", entry.field.name),
                    "new numbered field",
                ),
            };
            if !self.take_relation(&name, subject.clone(), &module, &at) {
                continue;
            }
            let mut columns = vec![tenant];
            columns.extend(scope);
            columns.push(col.clone());
            let op = DdlOp::CreatePartialIndex(PartialIndex {
                index: Index {
                    name,
                    table: table.clone(),
                    columns,
                    unique: true,
                    desc_nulls_last: Vec::new(),
                },
                filter: IndexFilter::Numbered { column: col },
            });
            self.step(Stage::Index, &table, op, &subject, reason);
        }
    }
}
