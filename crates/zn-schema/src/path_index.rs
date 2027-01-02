//! Indexes for declared paths (CLAUDE.md rule 18; docs/decisions.md section 5 "Indexes for declared
//! paths"): every filter path `zn_engine::paths` marks `Cover::Derived` gets `(tenant_id, column,
//! id)`, an equality condition of a record rule that every read of one of its roles carries gets
//! `(tenant_id, column, <default order>, id)` in its place, a view's default grouping gets
//! `(tenant_id, k1[, k2], <default order>, id)` (the group route's group page and each group's
//! records), and every default order the primary key does not serve gets `(tenant_id, t1, t2, ...,
//! id)`
//! with each term in its direction (`DESC NULLS LAST` for a descending one; every column ascending,
//! read backward, for an all-descending order of never-null terms; `zn_engine::paths::orders`),
//! built `CONCURRENTLY` (R1 on a table that may hold rows), so a
//! filtered page reads one range in id order and a page in the default order, first or deep, one
//! range in that order, neither with a sort. A filter on an order's single column and the order
//! share one index. One whose path is gone is dropped in the contract phase, or in expand before
//! anything else when a field of it lost its bound (a long value would make an insert fail while
//! the old release serves). What the database holds comes from the installed state
//! (`PlanInput::path_indexes`), never from the installed manifests, so a database installed before
//! these indexes existed gets them on its next plan.
//!
//! An index whose model or field is retired, belongs to a bridge that waits, or whose file a dev
//! build switched off, stays: retiring touches nothing physical, and the others plan nothing. A downgrade on a newer
//! database keeps every one whose fields are still bounded (`PlanInput::keep_path_indexes`): this
//! planner may not know the rule that made it.

use std::collections::BTreeMap;

use zn_engine::paths::{Leaf, Planned, planned, unbounded};
use zn_sql::Ident;
use zn_sql::ddl::{DdlOp, Index, TENANT_COLUMN};

use crate::plan::{CatalogChange, PathColumn, PathIndex, Stage};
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
                let what = format!("the path index of {} ({})", table.as_str(), index.shown());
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
        // One list with the registry's (`zn_engine::paths::planned`): orders first, so an index an
        // order and a filter share is planned for the order, then the filter paths.
        for planned in planned(self.modules.active()) {
            let columns: Option<Vec<PathColumn>> = planned
                .terms()
                .iter()
                .map(|(leaf, desc)| {
                    self.leaf_column(leaf).map(|column| PathColumn {
                        column,
                        desc: *desc,
                    })
                })
                .collect();
            let Some(columns) = columns else {
                continue;
            };
            let key = PathIndex {
                model: planned.model().clone(),
                columns,
            };
            if wanted.contains_key(&key) {
                continue;
            }
            let why = match planned {
                Planned::Order(order) => Wanted {
                    reason: format!("declared path: the default order {}", key.shown()),
                    subject: order.model_id,
                    module: order.module,
                    pointer: order.pointer,
                },
                Planned::Listed(need, _) => Wanted {
                    subject: format!("{}.{}", need.model_id, need.leaf_name()),
                    reason: format!("declared path: {}, in the default order", need.used),
                    module: need.module,
                    pointer: need.pointer,
                },
                Planned::Grouped(need, _) => Wanted {
                    subject: format!("{}.{}", need.model_id, need.leaf_name()),
                    reason: format!("declared path: {}, then the default order", need.used),
                    module: need.module,
                    pointer: need.pointer,
                },
                Planned::Filter(need) => Wanted {
                    subject: format!("{}.{}", need.model_id, need.leaf_name()),
                    reason: format!("declared path: {}", need.used),
                    module: need.module,
                    pointer: need.pointer,
                },
            };
            wanted.insert(key, why);
        }
        // A release planned again changes exactly the indexes it recorded, whatever this planner
        // would want today (`PlanInput::path_indexes_recorded`).
        let recorded = self.path_indexes_recorded;
        for (key, why) in &wanted {
            if !installed.contains(key) && recorded.is_none_or(|r| r.contains(key)) {
                self.create_path_index(key, why);
            }
        }
        for key in installed {
            let kept = recorded.map_or_else(|| wanted.contains_key(key), |r| r.contains(key));
            if !kept
                && let Some(bounded) = self.still_declared(key)
                && !(bounded && self.keep_path_indexes)
            {
                self.drop_path_index(key, bounded);
            }
        }
    }

    /// The column a leaf is; `None` when its field has no column (a finding was reported for it).
    fn leaf_column(&self, leaf: &Leaf) -> Option<Ident> {
        match leaf {
            Leaf::System(name) => Ident::new(name).ok(),
            Leaf::Field(key) => self.columns.get(key).cloned(),
        }
    }

    fn create_path_index(&mut self, key: &PathIndex, why: &Wanted) {
        let Some(table) = self.tables.get(&key.model).cloned() else {
            return;
        };
        let (module, pointer) = (why.module.as_str(), why.pointer.as_str());
        let (Some(name), Some(tenant)) = (
            self.ident(key.name(&table), module, pointer, "index"),
            self.ident(Ident::new(TENANT_COLUMN), module, pointer, "tenant column"),
        ) else {
            return;
        };
        let what = format!("the path index of {}", why.subject);
        if !self.take_relation(&name, what, module, pointer) {
            return;
        }
        let mut columns = Vec::with_capacity(key.columns.len() + 1);
        columns.push(tenant);
        columns.extend(key.columns.iter().map(|c| c.column.clone()));
        let op = DdlOp::CreateIndex(Index {
            name,
            table: table.clone(),
            columns,
            unique: false,
            desc_nulls_last: key
                .columns
                .iter()
                .filter(|c| c.desc)
                .map(|c| c.column.clone())
                .collect(),
        });
        self.step(Stage::Index, &table, op, &why.subject, &why.reason);
        self.changes.push(CatalogChange::AddPathIndex(key.clone()));
    }

    /// Whether the installed index's model is still declared and each of its columns is a system
    /// column or a declared field's, with whether every one is still bounded
    /// (`zn_engine::paths::unbounded`); `None` when its model or a field is retired or switched
    /// off: then it stays.
    fn still_declared(&self, key: &PathIndex) -> Option<bool> {
        if !self.new.models.contains_key(&key.model) {
            return None;
        }
        let mut bounded = true;
        for c in &key.columns {
            if zn_engine::physical::SYSTEM_COLUMNS.contains(&c.column.as_str()) {
                continue;
            }
            let (_, entry) = self
                .new
                .fields_of(&key.model)
                .find(|(field, _)| self.columns.get(field) == Some(&c.column))?;
            bounded &= unbounded(&entry.field.kind).is_none();
        }
        Some(bounded)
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
            .map_or_else(String::new, |m| format!("{} ({})", m.model.id, key.shown()));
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
