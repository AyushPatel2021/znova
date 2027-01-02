//! Vanished models and fields: retired (soft drop, no data touched), or refused with `M010` when
//! another one appeared at the same time and no retirement was recorded (an unrecorded rename).
//!
//! A retired column keeps its values, but its foreign key is dropped in the contract phase (metadata
//! only): a `restrict` key would keep blocking deletes of records nobody refers to any more, and a
//! `cascade` key would delete live rows or archived links. A retired required column drops NOT NULL
//! in the expand phase, so the new release can insert without it.

use zn_engine::manifest::{Field, FieldKind};
use zn_engine::physical::{
    FieldKey, LINK_SOURCE, LINK_TARGET, ObjectKind, is_file_reference, object_name,
};
use zn_sql::Ident;
use zn_sql::ddl::DdlOp;

use crate::code;
use crate::column::{Storage, storage};
use crate::inventory::FieldEntry;
use crate::plan::{CatalogChange, Stage};
use crate::planner::Planner;

impl Planner<'_> {
    pub(crate) fn retire_models(&mut self) {
        let vanished: Vec<_> = self
            .old
            .models
            .iter()
            .filter(|(k, _)| !self.new.models.contains_key(*k))
            .map(|(k, e)| (k.clone(), *e))
            .collect();
        for (key, entry) in vanished {
            if self.disabled_by(&key.module, &[&entry.model.id]) {
                let id = &entry.model.id;
                let what = format!("model {id} (stable id {})", key.stable_id);
                self.keep_disabled(&key.module, &what);
                continue;
            }
            let appeared: Vec<&str> = self
                .new
                .models
                .iter()
                .filter(|(k, _)| k.module == key.module && !self.old.models.contains_key(*k))
                .map(|(_, e)| e.model.id.as_str())
                .collect();
            if !appeared.is_empty() && !self.retired.models.contains(&key) {
                let id = &entry.model.id;
                self.findings.push(code::error(
                    code::RENAME_OR_RETIRE,
                    entry.module,
                    "/models",
                    format!(
                        "model {id} (stable id {}) is gone while {} appeared",
                        key.stable_id,
                        appeared.join(", ")
                    ),
                    Some(format!(
                        "run `zn rename {id} <new id>` if it was renamed, or `zn retire {id}`"
                    )),
                ));
                continue;
            }
            self.changes
                .push(CatalogChange::RetireModel { model: key.clone() });
            let fields: Vec<_> = self
                .old
                .fields_of(&key)
                .map(|(k, e)| (k.clone(), e.clone()))
                .collect();
            for (field_key, field) in fields {
                let subject = format!("{}.{}", entry.model.id, field.field.name);
                self.drop_foreign_keys(&field_key, &field, &subject);
            }
        }
    }

    /// Fields that vanished from a model that is still declared.
    pub(crate) fn retire_fields(&mut self) {
        let vanished: Vec<_> = self
            .old
            .fields
            .iter()
            .filter(|(k, _)| {
                !self.new.fields.contains_key(*k) && self.new.models.contains_key(&k.model)
            })
            .map(|(k, e)| (k.clone(), e.clone()))
            .collect();
        for (key, entry) in vanished {
            self.retire_field(&key, &entry);
        }
    }

    fn retire_field(&mut self, key: &FieldKey, entry: &FieldEntry<'_>) {
        let Some(model) = self.new.models.get(&key.model).copied() else {
            return;
        };
        let subject = format!("{}.{}", model.model.id, entry.field.name);
        let installed_id = self.old.models.get(&key.model).map(|m| m.model.id.as_str());
        let ids: Vec<&str> = [Some(model.model.id.as_str()), installed_id]
            .into_iter()
            .flatten()
            .collect();
        if key.declared_by != key.model.module && self.disabled_by(&key.declared_by, &ids) {
            let what = format!("field {subject} (stable id {})", key.stable_id);
            self.keep_disabled(&key.declared_by, &what);
            return;
        }
        // Only fields that store something can be renamed into one another.
        let stores = |f: &Field| storage(f) != Storage::None;
        let appeared: Vec<&str> = self
            .new
            .fields_of(&key.model)
            .filter(|(k, e)| {
                k.declared_by == key.declared_by
                    && !self.old.fields.contains_key(*k)
                    && stores(e.field)
            })
            .map(|(_, e)| e.field.name.as_str())
            .collect();
        if stores(entry.field) && !appeared.is_empty() && !self.retired.fields.contains(key) {
            self.findings.push(code::error(
                code::RENAME_OR_RETIRE,
                &key.declared_by,
                &model.pointer(),
                format!("field {subject} (stable id {}) is gone while {} appeared", key.stable_id, appeared.join(", ")),
                Some(format!("run `zn rename {subject} <new name>` if it was renamed, or `zn retire {subject}`")),
            ));
            return;
        }
        self.changes
            .push(CatalogChange::RetireField { field: key.clone() });
        if entry.field.required
            && !self.is_loose(key)
            && matches!(storage(entry.field), Storage::Column(_))
            && let (Some(table), Some(col)) = (
                self.tables.get(&key.model).cloned(),
                self.columns.get(key).cloned(),
            )
        {
            let op = DdlOp::DropNotNull {
                table: table.clone(),
                column: col,
            };
            let reason = "retired required field: new code no longer writes it";
            self.step(Stage::AlterColumn, &table, op, &subject, reason);
        }
        self.drop_foreign_keys(key, entry, &subject);
    }

    /// Contract steps dropping the foreign keys a retired field owns: its reference, or both keys of
    /// its link table.
    fn drop_foreign_keys(&mut self, key: &FieldKey, entry: &FieldEntry<'_>, subject: &str) {
        let Some(physical) = self.columns.get(key).cloned() else {
            return;
        };
        let owned: Vec<(Ident, &str)> = match (storage(entry.field), &entry.field.kind) {
            (Storage::Column(_), FieldKind::Ref { .. }) => match self.tables.get(&key.model) {
                Some(table) => vec![(table.clone(), physical.as_str())],
                None => return,
            },
            // A file reference has its key too; the empty handle a file field had before has none.
            (Storage::Column(_), FieldKind::File { .. }) if is_file_reference(&physical) => {
                match self.tables.get(&key.model) {
                    Some(table) => vec![(table.clone(), physical.as_str())],
                    None => return,
                }
            }
            (Storage::Link { .. }, _) => vec![
                (physical.clone(), LINK_SOURCE),
                (physical.clone(), LINK_TARGET),
            ],
            _ => return,
        };
        let owned: Vec<(Ident, String)> =
            owned.into_iter().map(|(t, s)| (t, s.to_owned())).collect();
        for (table, column) in owned {
            let resolved = object_name(&table, &column, ObjectKind::ForeignKey);
            let Some(name) = self.ident(resolved, &key.declared_by, &entry.pointer, "foreign key")
            else {
                continue;
            };
            let op = DdlOp::DropConstraint {
                table: table.clone(),
                name,
            };
            self.step(
                Stage::DropForeignKey,
                &table,
                op,
                subject,
                "retired reference",
            );
        }
    }

    /// Whether `module`, as it is to be installed, switched off the file that defines one of `ids`
    /// (a model's installed and current id).
    fn disabled_by(&self, module: &str, ids: &[&str]) -> bool {
        self.modules
            .active()
            .iter()
            .filter(|m| m.module.name == module)
            .any(|m| ids.iter().any(|id| m.disables_model(id)))
    }

    /// A vanished model or field whose file is disabled: neither created nor retired, its table or
    /// column and its data stay as they are; the plan says so in a warning.
    fn keep_disabled(&mut self, module: &str, what: &str) {
        self.findings.push(code::warning(
            code::DISABLED_KEPT,
            module,
            "/module/disabled",
            format!("{what} is not loaded: its file is disabled, so it is kept as installed"),
            Some("re-enable the file before shipping; a dev build is never applied to a non-dev database".into()),
        ));
    }
}
