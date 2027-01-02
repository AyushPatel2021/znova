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

use zn_sql::num_key::KEY_SUFFIX;
use zn_sql::{Ident, IdentError};

use crate::manifest::{Field, FieldKind};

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
    /// The planner's index for a window filter's span (docs/decisions.md 4.2 part 3, #603; built
    /// with its compile in PR 1): subject the timeline's grouping column when it has one, then the
    /// start and the end, joined by `__` (`<table>__[<group>__]<start>__<end>__wx`).
    WindowIndex,
    /// The trigger function and the trigger that keep a number's key column ([`num_key_column`]): subject the
    /// number's column (`<table>__<column>__nk`). The two share the name; neither shares a namespace with
    /// tables and indexes.
    NumberKey,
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
            ObjectKind::WindowIndex => "wx",
            ObjectKind::NumberKey => "nk",
        }
    }
}

/// Name of an index or constraint: `<table>__<subject>__<ix|fk|ck|uq|px|wx|nk>`, where the subject is a column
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

// ── Reserved relation names ──

/// Relation name prefixes no module may reach: `zn_`, the framework's own tables (`zn_tenant`, `zn_job`;
/// decisions 7.1 "Framework-owned tables"), and `pg_`, Postgres' catalog, which an unqualified name finds
/// first (a module table `pg_class` would exist, but every compiled statement would read the catalog's).
/// Each is two lowercase letters and `_`, which [`reserved_module`]'s proof relies on (tested below).
pub const RESERVED_PREFIXES: [&str; 2] = ["zn_", "pg_"];

/// The reserved prefix `name` starts with, if any.
#[must_use]
pub fn reserved_relation(name: &str) -> Option<&'static str> {
    RESERVED_PREFIXES.into_iter().find(|p| name.starts_with(p))
}

/// The reserved prefix a table of `module` would start with, if any: for `zn`, `pg` and every name
/// starting with `zn_` or `pg_`.
///
/// Every physical name of a module starts with `<module>_`: its tables ([`table`]), and every link table
/// and object built from a table ([`link_table`], [`object_name`]), whose shortened form keeps the first
/// 54 bytes. A prefix is two letters and `_`, so a one-letter module (`x_`, `_` in second place) never
/// reaches one, and a longer module reaches one exactly when `<module>_` starts with it: only `zn` or
/// `pg`, or a name starting with `zn_` or `pg_`. Exhaustively tested below for short names.
#[must_use]
pub fn reserved_module(module: &str) -> Option<&'static str> {
    reserved_relation(&format!("{module}_"))
}

// ── File fields (docs/decisions.md 7.8 "A file field is a reference") ──

/// The end of every `file` field's column name: `__` keeps it apart from every authored name.
pub const FILE_SUFFIX: &str = "__file";

/// The column of a new `file` field: `<field>__file`, a reference to `zn_file`. A name over 63
/// bytes keeps a prefix and the hash of the full name before the suffix, so every file column ends
/// in [`FILE_SUFFIX`].
///
/// # Errors
/// The field name contains characters that are not valid in an identifier.
pub fn file_column(field: &str) -> Result<Ident, IdentError> {
    suffixed(field, FILE_SUFFIX)
}

/// Whether an installed `file` field's column is a reference ([`file_column`]). A column without
/// the suffix is the empty `jsonb` handle a `file` field had before, named after the field (an
/// authored name never holds `__`), which the planner retires for a reference.
#[must_use]
pub fn is_file_reference(column: &Ident) -> bool {
    column.as_str().ends_with(FILE_SUFFIX)
}

impl Catalog {
    /// The column of the stored field `field` (key `key`): recorded, or derived for a new one, a
    /// `file` field's by [`file_column`] and every other's by its name ([`Catalog::column`]).
    ///
    /// # Errors
    /// The field is new and its name is not a valid identifier.
    pub fn field_column(&self, key: &FieldKey, field: &Field) -> Result<Ident, IdentError> {
        match (&field.kind, self.columns.get(key)) {
            (_, Some(existing)) => Ok(existing.clone()),
            (FieldKind::File { .. }, None) => file_column(&field.name),
            (_, None) => Ident::new(&field.name),
        }
    }
}

/// `<name><suffix>`, where a name over 63 bytes keeps a prefix and the hash of the full name before the suffix.
fn suffixed(name: &str, suffix: &str) -> Result<Ident, IdentError> {
    let full = format!("{name}{suffix}");
    if full.len() <= MAX_NAME {
        return Ident::new(&full);
    }
    // Reject bad characters before slicing: an all-ASCII name makes the byte slice a char boundary.
    if let Some(c) = name
        .chars()
        .find(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_'))
    {
        return Err(IdentError::InvalidChar(c));
    }
    let hash = format!("{:08x}", fnv1a(&full));
    let keep = MAX_NAME - suffix.len() - hash.len() - 1;
    Ident::new(&format!("{}_{hash}{suffix}", &name[..keep]))
}

// ── Number keys (docs/decisions.md 5 "Indexes for declared paths", *Number keys*) ──

/// The column that holds the sort key of the number in `column`: `<column>__nk` (`zn_sql::num_key`). Named from
/// the physical column, which a rename of the field keeps. A name over 63 bytes keeps a prefix and the hash of
/// the full name before the suffix, so every key column ends in `zn_sql::num_key::KEY_SUFFIX`, which the
/// server's start reads it by.
///
/// # Errors
/// Never for a valid identifier.
pub fn num_key_column(column: &Ident) -> Result<Ident, IdentError> {
    suffixed(column.as_str(), KEY_SUFFIX)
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

    // ── Reserved relation names ──

    /// Every `snake_case` name up to `len` bytes over an alphabet that can spell each reserved prefix
    /// and miss it.
    fn snake_names(len: usize) -> Vec<String> {
        // The letters of every reserved prefix, so a prefix added later is enumerated too, plus a
        // letter, a digit and `_` that spell none of them.
        let mut alphabet: Vec<char> = RESERVED_PREFIXES.iter().flat_map(|p| p.chars()).collect();
        alphabet.extend(['a', '1', '_']);
        alphabet.sort_unstable();
        alphabet.dedup();
        let mut out = Vec::new();
        let mut frontier = vec![String::new()];
        for _ in 0..len {
            let mut next = Vec::new();
            for stem in &frontier {
                for &c in &alphabet {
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
    fn reserved_prefixes_are_two_letters_and_an_underscore() {
        for prefix in RESERVED_PREFIXES {
            let bytes = prefix.as_bytes();
            assert_eq!(bytes.len(), 3, "{prefix}");
            assert!(bytes[..2].iter().all(u8::is_ascii_lowercase), "{prefix}");
            assert_eq!(bytes[2], b'_', "{prefix}");
        }
    }

    #[test]
    fn reserved_prefixes_are_reached_exactly_by_their_names() {
        for (module, prefix) in [
            ("zn", "zn_"),
            ("zn_x", "zn_"),
            ("zn_tenant", "zn_"),
            ("pg", "pg_"),
            ("pg_stat", "pg_"),
        ] {
            assert_eq!(reserved_module(module), Some(prefix), "{module}");
        }
        for free in [
            "z", "n", "p", "znx", "z_n", "zzn", "zn1", "pgx", "p_g", "pz", "sales",
        ] {
            assert_eq!(reserved_module(free), None, "{free}");
        }
        assert_eq!(reserved_relation("zn_tenant_change"), Some("zn_"));
        assert_eq!(reserved_relation("pg_class"), Some("pg_"));
        assert_eq!(reserved_relation("znx_item"), None);
        assert_eq!(reserved_relation("zn"), None);
    }

    /// The proof of [`reserved_module`]: for every module and entity name of the test alphabet, the
    /// table, its link tables and its objects (shortened ones included) start with a reserved prefix
    /// exactly when the rule says the module reaches it, and with that prefix.
    #[test]
    fn no_other_module_renders_a_reserved_relation() {
        let modules = snake_names(4);
        let entities = snake_names(2);
        let long = "a".repeat(55);
        for named in ["zn", "zn_z", "pg", "pg_g"] {
            assert!(modules.iter().any(|m| m == named), "{named}");
        }
        for module in &modules {
            let reaches = reserved_module(module);
            for entity in entities.iter().chain([&long]) {
                let Ok(t) = table(&format!("{module}:{entity}")) else {
                    continue;
                };
                let derived = [
                    link_table(&t, "tags").expect("link"),
                    object_name(&t, "id", ObjectKind::PrimaryKey).expect("pk"),
                    object_name(&t, &long, ObjectKind::PathIndex).expect("hashed"),
                ];
                assert_eq!(reserved_relation(t.as_str()), reaches, "{t}");
                for name in derived {
                    assert_eq!(reserved_relation(name.as_str()), reaches, "{name}");
                }
            }
        }
    }

    #[test]
    fn a_file_column_ends_in_its_suffix_at_any_length() {
        assert_eq!(file_column("photo"), Ok(ident("photo__file")));
        assert!(is_file_reference(&ident("photo__file")));
        assert!(!is_file_reference(&ident("photo")));
        let at = "a".repeat(MAX_NAME - FILE_SUFFIX.len());
        assert_eq!(file_column(&at), Ok(ident(&format!("{at}__file"))));
        let long = "b".repeat(MAX_NAME);
        let one = file_column(&long).expect("hashed");
        let two = file_column(&format!("{}c", &long[..MAX_NAME - 1])).expect("hashed");
        assert_eq!(one.as_str().len(), MAX_NAME);
        assert!(is_file_reference(&one), "{one}");
        assert_ne!(one, two, "different names stay apart after shortening");
        assert_eq!(file_column(&long), Ok(one), "stable");
        assert!(file_column("Bad").is_err());
        assert!(file_column(&"Ü".repeat(40)).is_err());
    }

    #[test]
    fn a_file_field_is_stored_under_its_recorded_or_derived_reference() {
        let field: Field = serde_json::from_value(serde_json::json!({
            "name": "photo", "stable_id": 3, "label": "Photo", "help": "A photo",
            "type": {"kind": "file"}
        }))
        .expect("a field");
        let text: Field = serde_json::from_value(serde_json::json!({
            "name": "title", "stable_id": 4, "label": "Title", "help": "A title",
            "type": {"kind": "text"}
        }))
        .expect("a field");
        let key = |stable_id| FieldKey {
            model: model("crm", 1),
            declared_by: "crm".into(),
            stable_id,
        };
        let mut catalog = Catalog::default();
        assert_eq!(
            catalog.field_column(&key(3), &field),
            Ok(ident("photo__file"))
        );
        assert_eq!(catalog.field_column(&key(4), &text), Ok(ident("title")));
        // An installed field keeps what was recorded: the old handle until the planner moves it.
        catalog.insert_column(key(3), ident("photo"));
        assert_eq!(catalog.field_column(&key(3), &field), Ok(ident("photo")));
    }

    #[test]
    fn a_window_index_names_its_group_start_and_end() {
        let t = ident("plan_task");
        assert_eq!(
            object_name(&t, "starts_on__ends_on", ObjectKind::WindowIndex),
            Ok(ident("plan_task__starts_on__ends_on__wx"))
        );
        assert_eq!(
            object_name(&t, "owner__starts_on__ends_on", ObjectKind::WindowIndex),
            Ok(ident("plan_task__owner__starts_on__ends_on__wx"))
        );
    }

    #[test]
    fn a_number_key_column_ends_in_its_suffix_at_any_length() {
        assert_eq!(num_key_column(&ident("price")), Ok(ident("price__nk")));
        let at = "a".repeat(MAX_NAME - KEY_SUFFIX.len());
        assert_eq!(num_key_column(&ident(&at)), Ok(ident(&format!("{at}__nk"))));
        let long = "b".repeat(MAX_NAME);
        let one = num_key_column(&ident(&long)).expect("hashed");
        let other = ident(&format!("{}c", &long[..MAX_NAME - 1]));
        let two = num_key_column(&other).expect("hashed");
        assert_eq!(one.as_str().len(), MAX_NAME);
        assert!(one.as_str().ends_with(KEY_SUFFIX), "{one}");
        assert_ne!(one, two, "different names stay apart after shortening");
        assert_eq!(
            num_key_column(&ident(&long)),
            Ok(one.clone()),
            "the same name every time"
        );
        // The op of zn-sql takes what this crate names.
        let t = ident("sales_order_line");
        let name = object_name(&t, "price", ObjectKind::NumberKey).expect("a name");
        assert_eq!(name, ident("sales_order_line__price__nk"));
        assert!(zn_sql::ddl::NumberKey::new(name, t, ident(&long), one).is_ok());
    }
}
