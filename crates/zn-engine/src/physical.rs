//! How models and fields map to tables and columns. The schema planner and the query compiler both use
//! these functions, so the two can never disagree.
//!
//! A column keeps the name it was created with. Renaming a field changes no DDL: the [`Catalog`] maps
//! the field's stable id to its existing column, and only fields created after the rename use the new
//! name.

use std::collections::HashMap;

use zn_sql::{Ident, IdentError};

/// Columns every model table has, in this order, before its own fields. Field names may not use them.
pub const SYSTEM_COLUMNS: [&str; 7] = [
    "tenant_id",
    "id",
    "version",
    "created_at",
    "updated_at",
    "created_by",
    "updated_by",
];

/// Columns of the link table behind a `ref_many` field.
pub const LINK_SOURCE: &str = "source";
pub const LINK_TARGET: &str = "target";

/// `sales:order_line` becomes `sales_order_line`.
///
/// # Errors
/// The id is not `<module>:<entity>` or the result is not a valid identifier.
pub fn table(model_id: &str) -> Result<Ident, IdentError> {
    match model_id.split_once(':') {
        Some((module, entity))
            if !module.is_empty() && !entity.is_empty() && !entity.contains(':') =>
        {
            Ident::new(&format!("{module}_{entity}"))
        }
        _ => Err(IdentError::InvalidChar(':')),
    }
}

/// Link table for a `ref_many` field: `<table>__<field>`.
///
/// # Errors
/// The combined name is not a valid identifier (most often: longer than 63 bytes).
pub fn link_table(model_id: &str, field: &str) -> Result<Ident, IdentError> {
    Ident::new(&format!("{}__{field}", table(model_id)?.as_str()))
}

/// Physical column names chosen when fields were first created, keyed by
/// `(model stable id, field stable id)`, for one module. Loaded from the installed state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Catalog {
    columns: HashMap<(u32, u32), Ident>,
}

impl Catalog {
    pub fn insert(&mut self, model: u32, field: u32, column: Ident) {
        self.columns.insert((model, field), column);
    }

    /// The column of an installed field, or the field's own name for a field not yet created.
    ///
    /// # Errors
    /// The field is new and its name is not a valid identifier.
    pub fn column(&self, model: u32, field: u32, name: &str) -> Result<Ident, IdentError> {
        match self.columns.get(&(model, field)) {
            Some(existing) => Ok(existing.clone()),
            None => Ident::new(name),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(
            table("sales:order_line").map(|i| i.as_str().to_owned()),
            Ok("sales_order_line".into())
        );
        assert!(table("sales").is_err());
        assert!(table(":x").is_err());
        assert!(table("a:b:c").is_err());
        assert_eq!(
            link_table("crm:lead", "tags").map(|i| i.as_str().to_owned()),
            Ok("crm_lead__tags".into())
        );
    }

    #[test]
    fn renamed_field_keeps_its_column() {
        let mut catalog = Catalog::default();
        catalog.insert(1, 7, Ident::new("fee").expect("valid"));
        assert_eq!(
            catalog
                .column(1, 7, "amount")
                .map(|i| i.as_str().to_owned()),
            Ok("fee".into())
        );
        assert_eq!(
            catalog.column(1, 8, "note").map(|i| i.as_str().to_owned()),
            Ok("note".into())
        );
    }
}
