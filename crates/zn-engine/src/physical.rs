//! How models and fields map to tables, columns, indexes and constraints. The schema planner and the
//! query compiler both use these functions, so the two can never disagree.
//!
//! A table or column keeps the name it was created with. Renaming a model or a field changes no DDL: the
//! [`Catalog`] maps stable ids to the existing physical names, and only objects created after the rename
//! use the new name.
//!
//! Stable ids are scoped:
//! - a model's stable id is unique within the module that owns it, so a model is identified by
//!   [`ModelKey`] `(owner module, model stable id)`;
//! - a field's stable id is unique within (declaring module, model), so a field added by an extension in
//!   another module never collides with the owner's own fields: [`FieldKey`].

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

/// Longest physical name Postgres keeps without truncation.
const MAX_NAME: usize = 63;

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

/// Link table for a `ref_many` field: `<table>__<field>`, shortened with a hash when too long.
///
/// # Errors
/// The table or field part contains characters that are not valid in an identifier.
pub fn link_table(table: &Ident, field: &str) -> Result<Ident, IdentError> {
    bounded(&format!("{}__{field}", table.as_str()))
}

/// What an index, constraint or sequence is for; the suffix of its physical name.
///
/// Every object a table owns is named here, never by Postgres defaults (`<table>_pkey`, `<table>_id_seq`),
/// because those share one namespace with tables and indexes and are truncated unpredictably.
/// Entity and field names never contain `__`, the separator of physical names, so a name built here can
/// never equal a table or link-table name (`zn check` and the planner both refuse `__`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectKind {
    Index,
    ForeignKey,
    Check,
    Unique,
    /// Primary key constraint; subject `id` (`<table>__id__pk`), or `link` for link tables.
    PrimaryKey,
    /// Identity sequence of the `id` column; subject `id` (`<table>__id__seq`).
    Sequence,
    /// The planner's index for a declared path (`crate::paths`): `(tenant_id, column, id)` for a
    /// filter no other index covers, `(tenant_id, t1, ..., id)` for a default order, each term in
    /// its direction; subject the columns joined by `__`, a descending one followed by `0desc`
    /// (`<table>__<column>__px`, `<table>__ordered_at__0desc__number__px`).
    PathIndex,
}

impl ObjectKind {
    fn suffix(self) -> &'static str {
        match self {
            ObjectKind::Index => "ix",
            ObjectKind::ForeignKey => "fk",
            ObjectKind::Check => "ck",
            ObjectKind::Unique => "uq",
            ObjectKind::PrimaryKey => "pk",
            ObjectKind::Sequence => "seq",
            ObjectKind::PathIndex => "px",
        }
    }
}

/// Name of an index or constraint: `<table>__<subject>__<ix|fk|ck|uq|px>`, where the subject is a column
/// name or a declared constraint name. Names over 63 bytes keep a readable prefix and end in an 8-digit
/// hash of the full name, so they stay unique and stable.
///
/// # Errors
/// The parts contain characters that are not valid in an identifier.
pub fn object_name(table: &Ident, subject: &str, kind: ObjectKind) -> Result<Ident, IdentError> {
    bounded(&format!("{}__{subject}__{}", table.as_str(), kind.suffix()))
}

/// The name itself when it fits; otherwise a prefix plus `_` and the FNV-1a hash of the full name.
fn bounded(full: &str) -> Result<Ident, IdentError> {
    if full.len() <= MAX_NAME {
        return Ident::new(full);
    }
    // Reject bad characters before slicing: an all-ASCII name makes the byte slice a char boundary.
    if let Some(c) = full
        .chars()
        .find(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_'))
    {
        return Err(IdentError::InvalidChar(c));
    }
    let hash = format!("{:08x}", fnv1a(full));
    Ident::new(&format!("{}_{hash}", &full[..MAX_NAME - hash.len() - 1]))
}

/// 32-bit FNV-1a: tiny, stable across platforms and releases, good enough to keep truncated names apart.
fn fnv1a(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    })
}

/// A model, identified by its owning module and its stable id there.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ModelKey {
    pub module: String,
    pub stable_id: u32,
}

/// A field, identified by its model, the module that declared it (the owner or an extension) and its
/// stable id within that pair.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FieldKey {
    pub model: ModelKey,
    pub declared_by: String,
    pub stable_id: u32,
}

/// Physical names chosen when tables and fields were first created, loaded from the installed state.
/// For a `ref_many` field the recorded name is its link table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Catalog {
    tables: HashMap<ModelKey, Ident>,
    columns: HashMap<FieldKey, Ident>,
}

impl Catalog {
    pub fn insert_table(&mut self, model: ModelKey, table: Ident) {
        self.tables.insert(model, table);
    }

    pub fn insert_column(&mut self, field: FieldKey, column: Ident) {
        self.columns.insert(field, column);
    }

    /// The table of an installed model, or the name derived from `model_id` for a new one.
    ///
    /// # Errors
    /// The model is new and its id does not produce a valid table name.
    pub fn table(&self, model: &ModelKey, model_id: &str) -> Result<Ident, IdentError> {
        match self.tables.get(model) {
            Some(existing) => Ok(existing.clone()),
            None => table(model_id),
        }
    }

    /// The column of an installed field, or the field's own name for a new one.
    ///
    /// # Errors
    /// The field is new and its name is not a valid identifier.
    pub fn column(&self, field: &FieldKey, name: &str) -> Result<Ident, IdentError> {
        match self.columns.get(field) {
            Some(existing) => Ok(existing.clone()),
            None => Ident::new(name),
        }
    }

    /// The link table of an installed `ref_many` field, or the name derived for a new one.
    ///
    /// # Errors
    /// The field is new and the derived name is not a valid identifier.
    pub fn link_table(
        &self,
        field: &FieldKey,
        table: &Ident,
        name: &str,
    ) -> Result<Ident, IdentError> {
        match self.columns.get(field) {
            Some(existing) => Ok(existing.clone()),
            None => link_table(table, name),
        }
    }
}

// ── Framework relations ──

/// The prefix of every relation the framework owns (`zn_tenant`, `zn_job`, `zn_tenant_change`; decisions
/// 7.1 "Framework-owned tables"). No module relation may start with it.
pub const FRAMEWORK_PREFIX: &str = "zn_";

/// Whether `name` lies in the framework's relation space (starts with [`FRAMEWORK_PREFIX`]).
#[must_use]
pub fn is_framework_relation(name: &str) -> bool {
    name.starts_with(FRAMEWORK_PREFIX)
}

/// Whether a table of `module` could start with [`FRAMEWORK_PREFIX`]: `zn` and every `zn_*` name.
///
/// Every physical name of a module starts with `<module>_`: its tables ([`table`]), and every link table
/// and object built from a table ([`link_table`], [`object_name`]), whose shortened form keeps the first
/// 54 bytes. So a module's names can reach the prefix only when `<module>_` and the prefix agree on
/// their common length, i.e. one is a prefix of the other. A one-letter module gives `x_`, whose second
/// byte is never `n`; a longer one decides it alone. Exhaustively tested below for short names.
#[must_use]
pub fn module_reaches_framework(module: &str) -> bool {
    let own = format!("{module}_");
    own.starts_with(FRAMEWORK_PREFIX) || FRAMEWORK_PREFIX.starts_with(&own)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ident(s: &str) -> Ident {
        Ident::new(s).expect("valid identifier")
    }

    fn model(module: &str, id: u32) -> ModelKey {
        ModelKey {
            module: module.into(),
            stable_id: id,
        }
    }

    #[test]
    fn table_names() {
        assert_eq!(table("sales:order_line"), Ok(ident("sales_order_line")));
        assert!(table("sales").is_err());
        assert!(table(":x").is_err());
        assert!(table("a:b:c").is_err());
        assert_eq!(
            link_table(&ident("crm_lead"), "tags"),
            Ok(ident("crm_lead__tags"))
        );
    }

    #[test]
    fn object_names_and_hashing() {
        let t = ident("sales_order");
        assert_eq!(
            object_name(&t, "customer", ObjectKind::ForeignKey),
            Ok(ident("sales_order__customer__fk"))
        );
        assert_eq!(
            object_name(&t, "id", ObjectKind::PrimaryKey),
            Ok(ident("sales_order__id__pk"))
        );
        assert_eq!(
            object_name(&t, "id", ObjectKind::Sequence),
            Ok(ident("sales_order__id__seq"))
        );
        assert_eq!(
            object_name(&t, "number", ObjectKind::Unique),
            Ok(ident("sales_order__number__uq"))
        );
        assert_eq!(
            object_name(&t, "ordered_at", ObjectKind::PathIndex),
            Ok(ident("sales_order__ordered_at__px"))
        );

        let long = ident(&"a".repeat(60));
        let one = object_name(&long, "first_field", ObjectKind::Index).expect("hashed");
        let two = object_name(&long, "second_field", ObjectKind::Index).expect("hashed");
        assert_eq!(one.as_str().len(), MAX_NAME);
        assert_ne!(
            one, two,
            "different full names must not collide after shortening"
        );
        assert_eq!(
            one,
            object_name(&long, "first_field", ObjectKind::Index).expect("hashed"),
            "stable"
        );
        assert!(object_name(&t, "Bad", ObjectKind::Check).is_err());
    }

    #[test]
    fn fnv1a_reference_values() {
        assert_eq!(fnv1a(""), 0x811c_9dc5);
        assert_eq!(fnv1a("a"), 0xe40c_292c);
    }

    #[test]
    fn renames_keep_physical_names() {
        let mut catalog = Catalog::default();
        let lead = model("crm", 1);
        catalog.insert_table(lead.clone(), ident("crm_lead"));
        assert_eq!(catalog.table(&lead, "crm:prospect"), Ok(ident("crm_lead")));
        assert_eq!(
            catalog.table(&model("crm", 2), "crm:stage"),
            Ok(ident("crm_stage"))
        );

        let fee = FieldKey {
            model: lead.clone(),
            declared_by: "crm".into(),
            stable_id: 7,
        };
        catalog.insert_column(fee.clone(), ident("fee"));
        assert_eq!(catalog.column(&fee, "amount"), Ok(ident("fee")));
    }

    #[test]
    fn extension_fields_do_not_collide_with_owner_fields() {
        let mut catalog = Catalog::default();
        let lead = model("crm", 1);
        let own = FieldKey {
            model: lead.clone(),
            declared_by: "crm".into(),
            stable_id: 3,
        };
        let ext = FieldKey {
            model: lead,
            declared_by: "sales_crm".into(),
            stable_id: 3,
        };
        catalog.insert_column(own.clone(), ident("stage"));
        assert_eq!(catalog.column(&own, "stage"), Ok(ident("stage")));
        assert_eq!(catalog.column(&ext, "quote"), Ok(ident("quote")));
    }

    // ── Framework relations ──

    /// Every `snake_case` name up to `len` bytes over an alphabet that can spell the prefix and miss it.
    fn snake_names(len: usize) -> Vec<String> {
        let mut out = Vec::new();
        let mut frontier = vec![String::new()];
        for _ in 0..len {
            let mut next = Vec::new();
            for stem in &frontier {
                for c in ['z', 'n', 'a', '1', '_'] {
                    let name = format!("{stem}{c}");
                    let first_ok = name.starts_with(|c: char| c.is_ascii_lowercase());
                    if first_ok && !name.contains("__") {
                        next.push(name);
                    }
                }
            }
            out.extend(next.iter().filter(|n| !n.ends_with('_')).cloned());
            frontier = next;
        }
        out
    }

    #[test]
    fn framework_prefix_is_reached_exactly_by_zn_and_zn_names() {
        assert!(module_reaches_framework("zn"));
        assert!(module_reaches_framework("zn_x"));
        assert!(module_reaches_framework("zn_tenant"));
        for safe in ["z", "n", "znx", "z_n", "zzn", "nz", "zn1", "sales"] {
            assert!(!module_reaches_framework(safe), "{safe}");
        }
        assert!(is_framework_relation("zn_tenant_change"));
        assert!(!is_framework_relation("znx_item"));
        assert!(!is_framework_relation("zn"));
    }

    /// The proof of [`module_reaches_framework`]: for every module and entity name of the test alphabet,
    /// the table, its link tables and its objects (shortened ones included) start with the prefix exactly
    /// when the rule says the module reaches it.
    #[test]
    fn no_other_module_renders_a_framework_relation() {
        let modules = snake_names(5);
        let entities = snake_names(3);
        let long = "a".repeat(55);
        assert!(modules.iter().any(|m| m == "zn") && modules.iter().any(|m| m == "zn_z"));
        for module in &modules {
            let reaches = module_reaches_framework(module);
            for entity in entities.iter().chain([&long]) {
                let Ok(t) = table(&format!("{module}:{entity}")) else {
                    continue;
                };
                let derived = [
                    link_table(&t, "tags").expect("link"),
                    object_name(&t, "id", ObjectKind::PrimaryKey).expect("pk"),
                    object_name(&t, &long, ObjectKind::PathIndex).expect("hashed"),
                ];
                assert_eq!(is_framework_relation(t.as_str()), reaches, "{t}");
                for name in derived {
                    assert_eq!(is_framework_relation(name.as_str()), reaches, "{name}");
                }
            }
        }
    }
}
