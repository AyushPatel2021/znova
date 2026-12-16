//! Indexes for declared paths (CLAUDE.md rule 18; docs/decisions.md section 5 "Indexes for declared
//! paths"): every path `zn_engine::paths` marks [`Cover::Derived`] gets `(tenant_id, column, id)`,
//! built `CONCURRENTLY` (R1 on a table that may hold rows), so a filter on the column, or a sort on
//! it, reads a range of the index and pages by id without a sort. One whose path is gone is dropped
//! in the contract phase. What the database holds comes from the installed state
//! (`PlanInput::path_indexes`), never from the installed manifests, so a database installed before
//! these indexes existed gets them on its next plan.
//!
//! An index whose model or field is retired, or whose file a dev build switched off, stays: retiring
//! touches nothing physical, and a switched-off file plans nothing.

use std::collections::BTreeMap;

use zn_engine::paths::{Cover, Leaf, Need, needs};
use zn_engine::physical::{ObjectKind, object_name};
use zn_sql::Ident;
use zn_sql::ddl::{DdlOp, Index, TENANT_COLUMN};

use crate::plan::{CatalogChange, PathIndex, Stage};
use crate::planner::Planner;

/// Why an index is planned, from the first path that needs it.
struct Wanted {
    subject: String,
    reason: String,
    module: String,
    pointer: String,
}

impl Planner<'_> {
    /// Claims the names of the installed indexes for declared paths.
    pub(crate) fn reserve_path_indexes(&mut self) {
        let Some(installed) = self.path_indexes else {
            return;
        };
        for index in installed {
            let Some(table) = self.tables.get(&index.model).cloned() else {
                continue;
            };
            if let Ok(name) = object_name(&table, index.column.as_str(), ObjectKind::PathIndex) {
                let what = format!("the path index of {table}.{}", index.column);
                self.reserve_relation(name, what);
            }
        }
    }

    /// Creates the indexes declared paths need and the installed state lacks, and drops the
    /// installed ones no path needs. Runs after the field pass, which knows every column.
    pub(crate) fn path_indexes(&mut self) {
        let Some(installed) = self.path_indexes else {
            return;
        };
        let mut wanted: BTreeMap<PathIndex, Wanted> = BTreeMap::new();
        for need in needs(self.target) {
            if need.cover != Cover::Derived {
                continue;
            }
            if let Some(key) = self.path_index(&need) {
                wanted.entry(key).or_insert_with(|| Wanted {
                    subject: format!("{}.{}", need.model_id, need.leaf_name()),
                    reason: format!("declared path: {}", need.used),
                    module: need.module.clone(),
                    pointer: need.pointer.clone(),
                });
            }
        }
        for (key, why) in &wanted {
            if !installed.contains(key) {
                self.create_path_index(key, why);
            }
        }
        for key in installed {
            if !wanted.contains_key(key) && self.still_declared(key) {
                self.drop_path_index(key);
            }
        }
    }

    /// The model and column a derived need is on; `None` when its field has no column (a finding
    /// was reported for it).
    fn path_index(&self, need: &Need) -> Option<PathIndex> {
        let column = match &need.leaf {
            Leaf::System(name) => Ident::new(name).ok()?,
            Leaf::Field(key) => self.columns.get(key)?.clone(),
        };
        Some(PathIndex {
            model: need.model.clone(),
            column,
        })
    }

    fn create_path_index(&mut self, key: &PathIndex, why: &Wanted) {
        let Some(table) = self.tables.get(&key.model).cloned() else {
            return;
        };
        let (module, pointer) = (why.module.as_str(), why.pointer.as_str());
        let named = object_name(&table, key.column.as_str(), ObjectKind::PathIndex);
        let (Some(name), Some(tenant), Some(id)) = (
            self.ident(named, module, pointer, "index"),
            self.ident(Ident::new(TENANT_COLUMN), module, pointer, "tenant column"),
            self.ident(Ident::new("id"), module, pointer, "id column"),
        ) else {
            return;
        };
        let what = format!("the path index of {}", why.subject);
        if !self.take_relation(&name, what, module, pointer) {
            return;
        }
        let op = DdlOp::CreateIndex(Index {
            name,
            table: table.clone(),
            columns: vec![tenant, key.column.clone(), id],
            unique: false,
        });
        self.step(Stage::Index, &table, op, &why.subject, &why.reason);
        self.changes.push(CatalogChange::AddPathIndex(key.clone()));
    }

    /// Whether the installed index's model is still declared and its column is a system column or
    /// a declared field's: otherwise its model or field is retired or switched off, and it stays.
    fn still_declared(&self, key: &PathIndex) -> bool {
        if !self.new.models.contains_key(&key.model) {
            return false;
        }
        let system = zn_engine::physical::SYSTEM_COLUMNS.contains(&key.column.as_str());
        system
            || self
                .new
                .fields_of(&key.model)
                .any(|(field, _)| self.columns.get(field) == Some(&key.column))
    }

    fn drop_path_index(&mut self, key: &PathIndex) {
        let Some(table) = self.tables.get(&key.model).cloned() else {
            return;
        };
        let Ok(name) = object_name(&table, key.column.as_str(), ObjectKind::PathIndex) else {
            return;
        };
        let subject = self
            .new
            .models
            .get(&key.model)
            .map_or_else(String::new, |m| format!("{}.{}", m.model.id, key.column));
        let op = DdlOp::DropIndex { name };
        self.step(
            Stage::DropIndex,
            &table,
            op,
            &subject,
            "no declared path needs it",
        );
        self.changes.push(CatalogChange::DropPathIndex(key.clone()));
    }
}
