//! Indexes for declared paths (CLAUDE.md rule 18; docs/decisions.md section 5 "Indexes for declared
//! paths"): every path `zn_engine::paths` marks [`Cover::Derived`] gets `(tenant_id, column, id)`
//! (the column `DESC NULLS LAST` for a descending default order), built `CONCURRENTLY` (R1 on a
//! table that may hold rows), so a filter on the column, or a sort on it, reads a range of the index
//! and pages by id without a sort. One whose path is gone is dropped in the contract phase, or in
//! expand before anything else when its field lost its bound (a long value would make an insert
//! fail while the old release serves). What the database holds comes from the installed state
//! (`PlanInput::path_indexes`), never from the installed manifests, so a database installed before
//! these indexes existed gets them on its next plan.
//!
//! An index whose model or field is retired, or whose file a dev build switched off, stays: retiring
//! touches nothing physical, and a switched-off file plans nothing.

use std::collections::BTreeMap;

use zn_engine::paths::{Cover, Leaf, Need, needs, unbounded};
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
            if let Ok(name) = index.name(&table) {
                let what = format!(
                    "the path index of {}.{}",
                    table.as_str(),
                    index.column.as_str()
                );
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
            if !wanted.contains_key(key)
                && let Some(bounded) = self.still_declared(key)
            {
                self.drop_path_index(key, bounded);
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
            desc: need.desc,
        })
    }

    fn create_path_index(&mut self, key: &PathIndex, why: &Wanted) {
        let Some(table) = self.tables.get(&key.model).cloned() else {
            return;
        };
        let (module, pointer) = (why.module.as_str(), why.pointer.as_str());
        let (Some(name), Some(tenant), Some(id)) = (
            self.ident(key.name(&table), module, pointer, "index"),
            self.ident(Ident::new(TENANT_COLUMN), module, pointer, "tenant column"),
            self.ident(Ident::new("id"), module, pointer, "id column"),
        ) else {
            return;
        };
        let what = format!("the path index of {}", why.subject);
        if !self.take_relation(&name, what, module, pointer) {
            return;
        }
        // `id` breaks ties, unless the path is `id` itself (sorted descending).
        let mut columns = vec![tenant, key.column.clone()];
        if key.column != id {
            columns.push(id);
        }
        let op = DdlOp::CreateIndex(Index {
            name,
            table: table.clone(),
            columns,
            unique: false,
            desc_nulls_last: if key.desc {
                vec![key.column.clone()]
            } else {
                Vec::new()
            },
        });
        self.step(Stage::Index, &table, op, &why.subject, &why.reason);
        self.changes.push(CatalogChange::AddPathIndex(key.clone()));
    }

    /// Whether the installed index's model is still declared and its column is a system column or
    /// a declared field's, with whether that column is still bounded (`zn_engine::paths::unbounded`);
    /// `None` when its model or field is retired or switched off: then it stays.
    fn still_declared(&self, key: &PathIndex) -> Option<bool> {
        if !self.new.models.contains_key(&key.model) {
            return None;
        }
        if zn_engine::physical::SYSTEM_COLUMNS.contains(&key.column.as_str()) {
            return Some(true);
        }
        self.new
            .fields_of(&key.model)
            .find(|(field, _)| self.columns.get(field) == Some(&key.column))
            .map(|(_, entry)| unbounded(&entry.field.kind).is_none())
    }

    /// In the contract phase, or first in expand when the column lost its bound (`bounded` false).
    fn drop_path_index(&mut self, key: &PathIndex, bounded: bool) {
        let Some(table) = self.tables.get(&key.model).cloned() else {
            return;
        };
        let Ok(name) = key.name(&table) else {
            return;
        };
        let subject = self
            .new
            .models
            .get(&key.model)
            .map_or_else(String::new, |m| {
                format!("{}.{}", m.model.id, key.column.as_str())
            });
        let (stage, reason) = if bounded {
            (Stage::DropIndex, "no declared path needs it")
        } else {
            (
                Stage::DropUnboundIndex,
                "its field lost its bound: dropped before long values are allowed",
            )
        };
        let op = DdlOp::DropIndex { name };
        self.step(stage, &table, op, &subject, reason);
        self.changes.push(CatalogChange::DropPathIndex(key.clone()));
    }
}
