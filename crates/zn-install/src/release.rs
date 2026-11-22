//! The state a schema release records (the `state` document of `zn_schema_release`): the manifests the
//! plan went to (`target`), what the database now holds (`installed`, `zn_schema::installed_after`), the
//! retired stable ids it was planned with, and the physical catalog (the table of every model and the
//! column or link table of every stored field, by stable key).
//!
//! The catalog is kept here, not derived, because a renamed model keeps its table: the registry and the
//! next plan resolve names through it. Contract steps are planned again from the previous release and
//! this one's target and retired ids, so no DDL is ever stored.

use serde::{Deserialize, Serialize};
use zn_engine::manifest::Manifest;
use zn_engine::physical::{Catalog, FieldKey, ModelKey};
use zn_schema::{CatalogChange, Retired};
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

    #[must_use]
    pub fn retired(&self) -> Retired {
        Retired {
            models: self.retired_models.iter().map(Into::into).collect(),
            fields: self.retired_fields.iter().map(Into::into).collect(),
        }
    }

    /// The state after a plan with `changes` went from this state to `target`: new tables and columns
    /// are recorded (renames and retirements keep every physical name), `installed` becomes
    /// `installed_after`.
    #[must_use]
    pub fn next(&self, target: &[Manifest], retired: &Retired, changes: &[CatalogChange]) -> Self {
        let mut next = Self {
            target: target.to_vec(),
            installed: zn_schema::installed_after(&self.installed, target),
            retired_models: retired.models.iter().map(Into::into).collect(),
            retired_fields: retired.fields.iter().map(Into::into).collect(),
            tables: self.tables.clone(),
            columns: self.columns.clone(),
        };
        for change in changes {
            match change {
                CatalogChange::AddTable { model, table } => next.tables.push(TableName {
                    model: model.into(),
                    table: table.as_str().to_owned(),
                }),
                CatalogChange::AddColumn { field, column } => next.columns.push(ColumnName {
                    field: field.into(),
                    column: column.as_str().to_owned(),
                }),
                CatalogChange::RenameModel { .. }
                | CatalogChange::RenameField { .. }
                | CatalogChange::RetireModel { .. }
                | CatalogChange::RetireField { .. } => {}
            }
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
}
