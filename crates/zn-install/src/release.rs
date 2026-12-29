//! The state a schema release records (the `state` document of `zn_schema_release`): the manifests the
//! plan went to (`target`), what the database now holds (`installed`, `zn_schema::installed_after`), the
//! retired stable ids it was planned with, and the physical catalog (the table of every model and the
//! column or link table of every stored field, by stable key).
//!
//! The catalog is kept here, not derived, because a renamed model keeps its table: the registry and the
//! next plan resolve names through it. Contract steps are planned again from the previous release and
//! this one's target and retired ids, so no DDL is ever stored.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use zn_engine::manifest::Manifest;
use zn_engine::physical::{Catalog, FieldKey, ModelKey};
use zn_schema::{CatalogChange, Ids, PathColumn, PathIndex, Retired};
use zn_sql::Ident;

use crate::error::InstallError;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct State {
    pub target: Vec<Manifest>,
    pub installed: Vec<Manifest>,
    pub retired_models: Vec<ModelId>,
    pub retired_fields: Vec<FieldId>,
    pub tables: Vec<TableName>,
    pub columns: Vec<ColumnName>,
    /// The indexes for declared paths the database holds (docs/decisions.md section 5 "Indexes for
    /// declared paths"). `None` in a state recorded before they existed: that release plans again
    /// without them, so its contract still hashes to the plan it recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path_indexes: Option<Vec<PathIndexName>>,
    /// The model tables' ids are generated always (docs/decisions.md 5 "Ids generated always",
    /// #754): every release recorded from then on says so. Absent (false) in a state recorded
    /// before, so it reads and writes back byte for byte, and its release plans again as it did
    /// ([`State::ids`], [`State::recorded_ids`]).
    #[serde(default, skip_serializing_if = "is_false")]
    pub ids_always: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelId {
    pub module: String,
    pub model: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldId {
    pub module: String,
    pub model: u32,
    pub declared_by: String,
    pub field: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TableName {
    #[serde(flatten)]
    pub model: ModelId,
    pub table: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ColumnName {
    #[serde(flatten)]
    pub field: FieldId,
    pub column: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PathIndexName {
    #[serde(flatten)]
    pub model: ModelId,
    /// After `tenant_id`, in order (`zn_schema::PathIndex`).
    pub columns: Vec<PathColumnName>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathColumnName {
    pub column: String,
    /// The column is kept `DESC NULLS LAST` (a descending term of a default order).
    #[serde(default, skip_serializing_if = "is_false")]
    pub desc: bool,
    /// The column is a window's span from `column` to `span.end` (docs/decisions.md 4.2 part 3,
    /// #603): the shape a window index records, built from #603 PR 1. Absent on every other column,
    /// so a state recorded before it reads and writes back byte for byte.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<SpanName>,
}

/// The end of a window's span and the unit its range counts in (#603).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpanName {
    /// The end column; the span's start is the column it rides on.
    pub end: String,
    pub unit: SpanUnit,
}

/// What a span's range counts in: a `datetime` span in seconds, a `date` span in days.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpanUnit {
    Seconds,
    Days,
}

#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes skip predicates by reference"
)]
fn is_false(value: &bool) -> bool {
    !*value
}

impl From<&PathIndex> for PathIndexName {
    fn from(p: &PathIndex) -> Self {
        Self {
            model: (&p.model).into(),
            columns: p
                .columns
                .iter()
                .map(|c| PathColumnName {
                    column: c.column.as_str().to_owned(),
                    desc: c.desc,
                    span: None,
                })
                .collect(),
        }
    }
}

impl From<&ModelKey> for ModelId {
    fn from(k: &ModelKey) -> Self {
        Self {
            module: k.module.clone(),
            model: k.stable_id,
        }
    }
}

impl From<&ModelId> for ModelKey {
    fn from(k: &ModelId) -> Self {
        Self {
            module: k.module.clone(),
            stable_id: k.model,
        }
    }
}

impl From<&FieldKey> for FieldId {
    fn from(k: &FieldKey) -> Self {
        Self {
            module: k.model.module.clone(),
            model: k.model.stable_id,
            declared_by: k.declared_by.clone(),
            field: k.stable_id,
        }
    }
}

impl From<&FieldId> for FieldKey {
    fn from(k: &FieldId) -> Self {
        Self {
            model: ModelKey {
                module: k.module.clone(),
                stable_id: k.model,
            },
            declared_by: k.declared_by.clone(),
            stable_id: k.field,
        }
    }
}

impl State {
    /// The physical catalog the planner and the registry resolve names through.
    ///
    /// # Errors
    /// `ZN-M079` when a recorded name is not a valid identifier.
    pub fn catalog(&self) -> Result<Catalog, InstallError> {
        let ident =
            |s: &str| Ident::new(s).map_err(|e| InstallError::Record(format!("{s:?}: {e}")));
        let mut catalog = Catalog::default();
        for t in &self.tables {
            catalog.insert_table((&t.model).into(), ident(&t.table)?);
        }
        for c in &self.columns {
            catalog.insert_column((&c.field).into(), ident(&c.column)?);
        }
        Ok(catalog)
    }

    /// The indexes for declared paths the database holds; empty in a state recorded before they
    /// existed (see [`State::path_indexes`]).
    ///
    /// # Errors
    /// `ZN-M079` when a recorded column is not a valid identifier, or an index has none, or a
    /// column records a window's span, which this release does not build (#603 PR 1 does).
    pub fn held_path_indexes(&self) -> Result<BTreeSet<PathIndex>, InstallError> {
        self.path_indexes
            .iter()
            .flatten()
            .map(|p| {
                if p.columns.is_empty() {
                    return Err(InstallError::Record(format!(
                        "a path index of {}:{} without columns",
                        p.model.module, p.model.model
                    )));
                }
                let columns = p
                    .columns
                    .iter()
                    .map(|c| {
                        if c.span.is_some() {
                            return Err(InstallError::Record(format!(
                                "{:?} records a window's span, which a later release builds",
                                c.column
                            )));
                        }
                        Ident::new(&c.column)
                            .map(|column| PathColumn {
                                column,
                                desc: c.desc,
                            })
                            .map_err(|e| InstallError::Record(format!("{:?}: {e}", c.column)))
                    })
                    .collect::<Result<_, _>>()?;
                Ok(PathIndex {
                    model: (&p.model).into(),
                    columns,
                })
            })
            .collect()
    }

    #[must_use]
    pub fn retired(&self) -> Retired {
        Retired {
            models: self.retired_models.iter().map(Into::into).collect(),
            fields: self.retired_fields.iter().map(Into::into).collect(),
        }
    }

    /// The state after a plan with `changes` went from this state to `target`: new tables and columns
    /// are recorded (renames and retirements keep every physical name), path indexes added and
    /// dropped (always recorded, also when there are none), `installed` becomes `installed_after`.
    #[must_use]
    pub fn next(&self, target: &[Manifest], retired: &Retired, changes: &[CatalogChange]) -> Self {
        let mut next = Self {
            target: target.to_vec(),
            installed: zn_schema::installed_after(&self.installed, target),
            retired_models: retired.models.iter().map(Into::into).collect(),
            retired_fields: retired.fields.iter().map(Into::into).collect(),
            tables: self.tables.clone(),
            columns: self.columns.clone(),
            path_indexes: Some(self.path_indexes.clone().unwrap_or_default()),
            ids_always: true,
        };
        for change in changes {
            match change {
                CatalogChange::AddTable { model, table } => next.tables.push(TableName {
                    model: model.into(),
                    table: table.as_str().to_owned(),
                }),
                // A field has one column: a `file` field moved from its handle to its reference
                // (docs/decisions.md 7.8) replaces the one recorded before.
                CatalogChange::AddColumn { field, column } => {
                    let field = FieldId::from(field);
                    next.columns.retain(|c| c.field != field);
                    next.columns.push(ColumnName {
                        field,
                        column: column.as_str().to_owned(),
                    });
                }
                CatalogChange::AddPathIndex(index) => {
                    next.path_indexes.get_or_insert_default().push(index.into());
                }
                CatalogChange::DropPathIndex(index) => {
                    let gone = PathIndexName::from(index);
                    if let Some(held) = &mut next.path_indexes {
                        held.retain(|p| *p != gone);
                    }
                }
                CatalogChange::RenameModel { .. }
                | CatalogChange::RenameField { .. }
                | CatalogChange::RetireModel { .. }
                | CatalogChange::RetireField { .. } => {}
            }
        }
        if let Some(held) = &mut next.path_indexes {
            held.sort();
            held.dedup();
        }
        next.tables.sort();
        next.tables.dedup();
        next.columns.sort();
        next.columns.dedup();
        next
    }

    /// # Errors
    /// `ZN-M079` when `value` is not a state this crate wrote.
    pub fn from_json(value: serde_json::Value) -> Result<Self, InstallError> {
        serde_json::from_value(value).map_err(|e| InstallError::Record(e.to_string()))
    }

    /// # Errors
    /// `ZN-M079` in the unlikely case a manifest does not serialise.
    pub fn to_json(&self) -> Result<serde_json::Value, InstallError> {
        serde_json::to_value(self).map_err(|e| InstallError::Record(e.to_string()))
    }
}

// ── File fields (docs/decisions.md 7.8 "A file field is a reference") ──

impl State {
    /// Whether a framework from before file references recorded this state: its target holds a
    /// `file` field and no recorded column is a reference ([`zn_engine::physical::FILE_SUFFIX`]). A
    /// state this framework records holds a reference for every `file` field of its target (its
    /// plan moves every handle), and an older one holds none, so the two never mix.
    #[must_use]
    pub fn file_handles(&self) -> bool {
        let file = |f: &zn_engine::manifest::Field| {
            matches!(f.kind, zn_engine::manifest::FieldKind::File { .. })
        };
        let holds_file = self.target.iter().any(|m| {
            m.models.iter().flat_map(|x| &x.fields).any(file)
                || m.extensions.iter().flat_map(|e| &e.fields).any(file)
        });
        holds_file
            && !self
                .columns
                .iter()
                .any(|c| c.column.ends_with(zn_engine::physical::FILE_SUFFIX))
    }
}

// ── ids generated always (docs/decisions.md 5 "Ids generated always", #754) ──

impl State {
    /// How a plan from this installed state makes ids: its tables generated always already
    /// ([`Ids::Held`]), or not yet, so the plan flips each installed model table ([`Ids::Adopt`]).
    #[must_use]
    pub fn ids(&self) -> Ids {
        if self.ids_always {
            Ids::Held
        } else {
            Ids::Adopt
        }
    }

    /// How the release that recorded this state planned its ids from `before`: as [`State::ids`]
    /// of `before` when this framework recorded it, else as before #754 ([`Ids::Older`]), so the
    /// plan made again hashes to the one it recorded.
    #[must_use]
    pub fn recorded_ids(&self, before: &Self) -> Ids {
        if self.ids_always {
            before.ids()
        } else {
            Ids::Older
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ident(s: &str) -> Ident {
        Ident::new(s).unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn catalog_changes_add_names_and_round_trip() {
        let model = ModelKey {
            module: "demo".into(),
            stable_id: 1,
        };
        let field = FieldKey {
            model: model.clone(),
            declared_by: "demo".into(),
            stable_id: 2,
        };
        let changes = [
            CatalogChange::AddTable {
                model: model.clone(),
                table: ident("demo_item"),
            },
            CatalogChange::AddColumn {
                field: field.clone(),
                column: ident("name"),
            },
            CatalogChange::RetireField {
                field: field.clone(),
            },
        ];
        let mut retired = Retired::default();
        retired.fields.insert(field.clone());
        let next = State::default().next(&[], &retired, &changes);
        assert_eq!(next.tables.len(), 1);
        assert_eq!(next.columns.len(), 1);
        assert_eq!(next.retired(), retired);
        let again = next.next(&[], &retired, &changes);
        assert_eq!(again.tables, next.tables, "recording twice adds nothing");
        let catalog = next.catalog().map_err(|e| e.to_string());
        assert_eq!(
            catalog.and_then(|c| c.table(&model, "demo:renamed").map_err(|e| e.to_string())),
            Ok(ident("demo_item")),
            "a renamed model keeps its table"
        );
        let json = next.to_json().map_err(|e| e.to_string());
        let back = json.and_then(|j| State::from_json(j).map_err(|e| e.to_string()));
        assert_eq!(back, Ok(next));
    }

    #[test]
    fn foreign_documents_are_refused() {
        let err = State::from_json(serde_json::json!({"other": 1}))
            .err()
            .map(|e| e.code());
        assert_eq!(err, Some("ZN-M079"));
        let bad = State {
            tables: vec![TableName {
                model: ModelId {
                    module: "demo".into(),
                    model: 1,
                },
                table: "Bad Name".into(),
            }],
            ..State::default()
        };
        assert_eq!(bad.catalog().err().map(|e| e.code()), Some("ZN-M079"));
    }

    // ── Indexes for declared paths (SQL-5) ──

    fn path_index(column: &str) -> PathIndex {
        PathIndex::filter(
            ModelKey {
                module: "demo".into(),
                stable_id: 1,
            },
            ident(column),
        )
        .unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn path_indexes_are_recorded_added_and_dropped() {
        let old = State::default();
        assert_eq!(old.path_indexes, None, "a state from before them");
        assert_eq!(old.held_path_indexes().ok(), Some(BTreeSet::new()));
        let json = old.to_json().map_err(|e| e.to_string());
        assert_eq!(
            json.as_ref().map(|j| j.get("path_indexes").is_none()),
            Ok(true),
            "not written while unknown, so the state reads as it did"
        );
        let none = old.next(&[], &Retired::default(), &[]);
        assert_eq!(
            none.path_indexes,
            Some(vec![]),
            "recorded from now on, even empty"
        );
        let add = [
            CatalogChange::AddPathIndex(path_index("state")),
            CatalogChange::AddPathIndex(path_index("rank")),
            CatalogChange::AddPathIndex(path_index("state")),
        ];
        let added = none.next(&[], &Retired::default(), &add);
        let held = added.held_path_indexes().map_err(|e| e.to_string());
        assert_eq!(
            held,
            Ok([path_index("rank"), path_index("state")]
                .into_iter()
                .collect())
        );
        let drop = [CatalogChange::DropPathIndex(path_index("state"))];
        let dropped = added.next(&[], &Retired::default(), &drop);
        assert_eq!(
            dropped.held_path_indexes().ok(),
            Some([path_index("rank")].into_iter().collect())
        );
        let json = dropped.to_json().map_err(|e| e.to_string());
        let back = json.and_then(|j| State::from_json(j).map_err(|e| e.to_string()));
        assert_eq!(back, Ok(dropped));
        let held = |columns: Vec<PathColumnName>| State {
            path_indexes: Some(vec![PathIndexName {
                model: ModelId {
                    module: "demo".into(),
                    model: 1,
                },
                columns,
            }]),
            ..State::default()
        };
        let bad = held(vec![PathColumnName {
            column: "Bad Name".into(),
            desc: false,
            span: None,
        }]);
        assert_eq!(
            bad.held_path_indexes().err().map(|e| e.code()),
            Some("ZN-M079")
        );
        assert_eq!(
            held(vec![]).held_path_indexes().err().map(|e| e.code()),
            Some("ZN-M079")
        );
    }

    #[test]
    fn an_order_index_keeps_its_columns_and_directions() {
        let order = PathIndex {
            model: ModelKey {
                module: "demo".into(),
                stable_id: 1,
            },
            columns: [("ordered_at", true), ("number", false), ("id", false)]
                .into_iter()
                .map(|(c, desc)| PathColumn {
                    column: ident(c),
                    desc,
                })
                .collect(),
        };
        let state = State::default().next(
            &[],
            &Retired::default(),
            &[CatalogChange::AddPathIndex(order.clone())],
        );
        let json = state.to_json().map_err(|e| e.to_string());
        assert_eq!(
            json.as_ref().map(|j| j["path_indexes"].clone()),
            Ok(
                serde_json::json!([{"module": "demo", "model": 1, "columns": [
                    {"column": "ordered_at", "desc": true}, {"column": "number"}, {"column": "id"}
                ]}])
            )
        );
        let back = json.and_then(|j| State::from_json(j).map_err(|e| e.to_string()));
        assert_eq!(
            back.and_then(|s| s.held_path_indexes().map_err(|e| e.to_string())),
            Ok([order].into_iter().collect())
        );
    }

    #[test]
    fn a_file_field_moved_to_its_reference_keeps_one_column() {
        let field = FieldKey {
            model: ModelKey {
                module: "demo".into(),
                stable_id: 1,
            },
            declared_by: "demo".into(),
            stable_id: 2,
        };
        let add = |column: &str| CatalogChange::AddColumn {
            field: field.clone(),
            column: ident(column),
        };
        let other = FieldKey {
            stable_id: 3,
            ..field.clone()
        };
        let before = State::default().next(
            &[],
            &Retired::default(),
            &[
                add("photo"),
                CatalogChange::AddColumn {
                    field: other.clone(),
                    column: ident("name"),
                },
            ],
        );
        let moved = before.next(&[], &Retired::default(), &[add("photo__file")]);
        assert_eq!(moved.columns.len(), 2, "{:?}", moved.columns);
        let catalog = moved.catalog().map_err(|e| e.to_string());
        let Ok(catalog) = catalog else {
            panic!("{catalog:?}");
        };
        assert_eq!(catalog.column(&field, "photo"), Ok(ident("photo__file")));
        assert_eq!(catalog.column(&other, "name"), Ok(ident("name")));
        // Recorded twice, still one.
        let again = moved.next(&[], &Retired::default(), &[add("photo__file")]);
        assert_eq!(again.columns, moved.columns);
    }

    #[test]
    fn a_span_round_trips_is_left_out_when_absent_and_reads_back_as_m079() {
        let plain = r#"{"column":"starts_on"}"#;
        let column: PathColumnName = serde_json::from_str(plain).expect("plain column");
        assert_eq!(column.span, None);
        assert_eq!(serde_json::to_string(&column).ok().as_deref(), Some(plain));
        let spanned = r#"{"column":"starts_on","span":{"end":"ends_on","unit":"days"}}"#;
        let column: PathColumnName = serde_json::from_str(spanned).expect("span column");
        assert_eq!(
            column.span,
            Some(SpanName {
                end: "ends_on".into(),
                unit: SpanUnit::Days,
            })
        );
        assert_eq!(
            serde_json::to_string(&column).ok().as_deref(),
            Some(spanned)
        );
        for bad in [
            r#"{"column":"s","span":{"end":"e","unit":"hours"}}"#,
            r#"{"column":"s","span":{"end":"e","unit":"days","at":1}}"#,
            r#"{"column":"s","span":{"unit":"seconds"}}"#,
        ] {
            assert!(
                serde_json::from_str::<PathColumnName>(bad).is_err(),
                "{bad}"
            );
        }
        let state = State {
            path_indexes: Some(vec![PathIndexName {
                model: ModelId {
                    module: "demo".into(),
                    model: 1,
                },
                columns: vec![
                    column,
                    serde_json::from_str(r#"{"column":"id"}"#).expect("id"),
                ],
            }]),
            ..State::default()
        };
        let back = state
            .to_json()
            .map_err(|e| e.to_string())
            .and_then(|j| State::from_json(j).map_err(|e| e.to_string()));
        assert_eq!(back.as_ref(), Ok(&state));
        assert_eq!(
            state.held_path_indexes().err().map(|e| e.code()),
            Some("ZN-M079")
        );
    }

    // ── ids generated always (#754) ──

    #[test]
    fn a_state_from_before_ids_always_reads_and_writes_as_it_did_and_plans_as_it_was() {
        let old = State::default();
        assert!(!old.ids_always, "absent reads false");
        let json = old.to_json().map_err(|e| e.to_string());
        assert_eq!(
            json.as_ref().map(|j| j.get("ids_always").is_none()),
            Ok(true),
            "not written while false, so the state reads byte for byte as it did"
        );
        assert_eq!(
            old.ids(),
            Ids::Adopt,
            "its installed tables are flipped next"
        );
        let next = old.next(&[], &Retired::default(), &[]);
        assert!(next.ids_always, "every release from #754 records it");
        let json = next.to_json().map_err(|e| e.to_string());
        assert_eq!(
            json.as_ref().map(|j| j.get("ids_always").cloned()),
            Ok(Some(serde_json::Value::Bool(true)))
        );
        let back = json.and_then(|j| State::from_json(j).map_err(|e| e.to_string()));
        assert_eq!(back.as_ref(), Ok(&next));
        assert_eq!(next.ids(), Ids::Held);
        // The release that recorded a state planned its ids from the one before it: as that one
        // says when this framework recorded it, else as before #754.
        assert_eq!(next.recorded_ids(&old), Ids::Adopt);
        assert_eq!(next.recorded_ids(&next), Ids::Held);
        assert_eq!(old.recorded_ids(&next), Ids::Older);
        assert_eq!(old.recorded_ids(&old), Ids::Older);
    }
}
