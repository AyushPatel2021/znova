//! Held bridges in a plan, and the loose columns they leave (docs/decisions.md 5 "A held bridge",
//! #1083).
//!
//! A column is **loose** when its field is required and it holds no `NOT NULL`. A bridge that waits
//! makes one of each of its required columns on a model that stays: nobody writes them while it
//! waits, so an insert would fail. When it returns the field is required again and the column stays
//! loose, since records made meanwhile hold no value in it; setting `NOT NULL` again is a later
//! migration's work, and the list of loose columns is its work list.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use zn_engine::physical::{FieldKey, ModelKey};
use zn_sql::Ident;
use zn_sql::ddl::DdlOp;

use crate::code;
use crate::column::{Storage, default_literal, storage};
use crate::plan::{CatalogChange, Stage};
use crate::planner::Planner;

/// A required field whose column holds no `NOT NULL`, so records may hold no value in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Loose {
    pub field: FieldKey,
    pub table: String,
    pub column: String,
    /// The release that made it so. Empty in that release's own list: its id is not known before
    /// it is recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<i64>,
}

impl Planner<'_> {
    /// Whether the installed column of `field` holds no `NOT NULL` although the field is required.
    pub(crate) fn is_loose(&self, field: &FieldKey) -> bool {
        self.loose.contains_key(field)
    }

    /// Records `column` of `table` as the loose column of `field`.
    pub(crate) fn loosen(&mut self, field: &FieldKey, table: &Ident, column: &Ident) {
        self.loose.insert(
            field.clone(),
            Loose {
                field: field.clone(),
                table: table.as_str().to_owned(),
                column: column.as_str().to_owned(),
                since: None,
            },
        );
    }

    /// Frees the required columns without a default that held bridges have on active models, so new
    /// records need no value in them, and says for each bridge what is kept. Asked of every held
    /// bridge, not only of one held from this release on: one built on another bridge keeps its
    /// `NOT NULL` while the model it extends waits too, and needs it gone when only that one
    /// returns. A column already loose gets no step again.
    pub(crate) fn held_bridges(&mut self) {
        let fields: Vec<_> = self
            .held
            .fields
            .iter()
            .filter(|(key, e)| {
                e.field.required
                    && matches!(storage(e.field), Storage::Column(_))
                    && !matches!(default_literal(e.field), Ok(Some(_)))
                    && !self.is_loose(key)
            })
            .map(|(k, e)| (k.clone(), e.field.name.clone()))
            .collect();
        for (key, name) in fields {
            let (Some(model), Some(table), Some(column)) = (
                self.new.models.get(&key.model),
                self.tables.get(&key.model).cloned(),
                self.columns.get(&key).cloned(),
            ) else {
                continue;
            };
            let subject = format!("{}.{name}", model.model.id);
            let op = DdlOp::DropNotNull {
                table: table.clone(),
                column: column.clone(),
            };
            let reason = "its module waits: new records hold no value in it";
            self.step(Stage::AlterColumn, &table, op, &subject, reason);
            self.loosen(&key, &table, &column);
        }
        for held in self.modules.held().iter().filter(|h| h.kept.is_some()) {
            let models = self.held.models.keys().filter(|k| k.module == held.name);
            let fields = self
                .held
                .fields
                .iter()
                .filter(|(k, _)| k.declared_by == held.name && k.model.module != held.name)
                .filter(|(_, e)| storage(e.field) != Storage::None);
            self.findings.push(code::warning(
                code::HELD,
                &held.name,
                "/module/depends",
                format!(
                    "{} waits for {}: {} model(s) and {} field(s) on models of other modules are kept \
                     with their records, not loaded",
                    held.name,
                    held.missing.join(", "),
                    models.count(),
                    fields.count()
                ),
                Some(format!("install {} to load them again", held.missing.join(", "))),
            ));
        }
    }

    /// `ZN-M280` for a required field whose column is loose and stays so.
    pub(crate) fn still_loose(&mut self, module: &str, pointer: &str, subject: &str) {
        self.findings.push(code::warning(
            code::HELD,
            module,
            pointer,
            format!(
                "{subject} is required, but records made while {module} waited may hold no value in it"
            ),
            Some("give them a value; new records are refused without one".into()),
        ));
    }

    /// Why a module that waited before is planned now, in front of a refusal: whoever added the
    /// module it waited for changed nothing in it. Empty for any other module.
    pub(crate) fn on_return(&self, module: &str) -> String {
        self.modules
            .returning(module)
            .map_or_else(String::new, |missing| {
                format!("{module} becomes active with {}; ", missing.join(", "))
            })
    }

    /// The loose columns once this plan has run: without the ones whose field is optional now, or
    /// retired with or without its model. One whose bridge waits stays, and so does one whose file a
    /// dev build switched off.
    pub(crate) fn loose_after(&mut self) -> Vec<Loose> {
        let mut models: BTreeSet<&ModelKey> = BTreeSet::new();
        let mut fields: BTreeSet<&FieldKey> = BTreeSet::new();
        for change in &self.changes {
            match change {
                CatalogChange::RetireModel { model } => {
                    models.insert(model);
                }
                CatalogChange::RetireField { field } => {
                    fields.insert(field);
                }
                _ => {}
            }
        }
        std::mem::take(&mut self.loose)
            .into_values()
            .filter(|l| {
                let key = &l.field;
                if let Some(entry) = self.new.fields.get(key) {
                    return entry.field.required;
                }
                if self.held.fields.contains_key(key) {
                    return self.new.models.contains_key(&key.model)
                        || self.held.models.contains_key(&key.model);
                }
                self.old.fields.contains_key(key)
                    && !fields.contains(key)
                    && !models.contains(&key.model)
            })
            .collect()
    }
}
