//! The filestore's tables (docs/decisions.md 7.8 "Tables"), in the framework migration
//! `files-0001-tables`: `zn_blob` (stored bytes, one row per tenant and SHA-256), `zn_file` (one row
//! per upload: the name, the served type and the field it was uploaded for), `zn_file_derived`
//! (previews and sanitised forms, which are blobs too) and `zn_blob_trash` (collected blobs waiting
//! for the delete delay). Tenant tables like every planner table: `tenant_id` leads every key and
//! index, the foreign keys are composite, FORCE RLS on the tenant policy, DML to the application
//! role.
//!
//! A `file` field's column references `zn_file (tenant_id, id)` `ON DELETE RESTRICT` (the planner,
//! `zn-schema`), and a record read joins its file and blob ([`crate::query::FileJoin`]).

use crate::IdentError;
use crate::ddl::{
    AppRole, Check, Column, ColumnType, CreateTable, DdlOp, DefaultExpr, ForeignKey, Generated,
    Identity, Index, NamedCheck, OnDelete, PrimaryKey, SqlText, TENANT_COLUMN, TableColumn,
};
use crate::ident::Ident;

/// The stored bytes, one row per tenant and content hash.
pub const BLOB_TABLE: &str = "zn_blob";
/// One row per upload.
pub const FILE_TABLE: &str = "zn_file";
/// A blob's previews and sanitised forms.
pub const DERIVED_TABLE: &str = "zn_file_derived";
/// Collected blobs waiting for the delete delay.
pub const TRASH_TABLE: &str = "zn_blob_trash";
/// The migration that creates them; zn-install lists it (`zn_install::framework_migrations`),
/// since every tenant table with a `file` field references `zn_file`.
pub const MIGRATION: &str = "files-0001-tables";
/// A blob's states, in the order a blob moves through them (decisions 7.8 "Pending until
/// checked"): reserved and being written, stored with its check enqueued, then judged.
pub const BLOB_STATES: [&str; 5] = ["storing", "pending", "clean", "rejected", "unscannable"];
/// Why a blob was rejected.
pub const REJECT_REASONS: [&str; 5] = ["infected", "archive", "image", "type", "svg"];
/// Bytes of a blob's content hash (SHA-256).
pub const SHA256_BYTES: u32 = 32;
/// Most bytes of a file name (the top of `ZN_FILES_NAME_BYTES`' range).
pub const NAME_BYTES_MAX: u32 = 1024;
/// Most characters of a media type (RFC 6838: 127 for the type, 127 for the subtype, and `/`).
pub const TYPE_CHARS_MAX: u32 = 255;
/// Most characters of a model id (`<module>:<model>`, each at most 63) or a field's stable key
/// (`<declaring module>:<stable id>`).
pub const KEY_CHARS_MAX: u32 = 127;

fn id(name: &str) -> Result<Ident, IdentError> {
    Ident::new(name)
}

/// `<table>__<subject>__<kind>`, as `zn_engine::physical::object_name` names it.
fn object(table: &str, subject: &str, kind: &str) -> Result<Ident, IdentError> {
    id(&format!("{table}__{subject}__{kind}"))
}

fn column(name: &str, ty: ColumnType, not_null: bool) -> Result<TableColumn, IdentError> {
    Ok(TableColumn::Plain(Column {
        name: id(name)?,
        ty,
        not_null,
        default: None,
    }))
}

/// `timestamptz NOT NULL DEFAULT now()`.
fn stamp(name: &str) -> Result<TableColumn, IdentError> {
    Ok(TableColumn::Plain(Column {
        name: id(name)?,
        ty: ColumnType::Timestamptz,
        not_null: true,
        default: Some(DefaultExpr::Now),
    }))
}

fn identity(table: &str) -> Result<TableColumn, IdentError> {
    Ok(TableColumn::Identity(Identity {
        column: id("id")?,
        sequence: object(table, "id", "seq")?,
        start: 1,
        generated: Generated::Always,
    }))
}

fn named(table: &str, column: &str, check: Check) -> Result<NamedCheck, IdentError> {
    Ok(NamedCheck {
        name: object(table, column, "ck")?,
        check,
    })
}

fn max_chars(table: &str, name: &str, max: u32) -> Result<NamedCheck, IdentError> {
    named(
        table,
        name,
        Check::MaxChars {
            column: id(name)?,
            max,
        },
    )
}

fn one_of(table: &str, name: &str, values: &[&str]) -> Result<NamedCheck, IdentError> {
    named(
        table,
        name,
        Check::OneOf {
            column: id(name)?,
            values: values.iter().copied().filter_map(SqlText::new).collect(),
        },
    )
}

fn key(table: &str, subject: &str, columns: &[&str]) -> Result<PrimaryKey, IdentError> {
    Ok(PrimaryKey {
        name: object(table, subject, "pk")?,
        columns: columns.iter().map(|c| id(c)).collect::<Result<_, _>>()?,
    })
}

fn index(table: &str, column: &str, unique: bool) -> Result<DdlOp, IdentError> {
    Ok(DdlOp::CreateIndex(Index {
        name: object(table, column, if unique { "uq" } else { "ix" })?,
        table: id(table)?,
        columns: vec![id(TENANT_COLUMN)?, id(column)?],
        unique,
        desc_nulls_last: Vec::new(),
    }))
}

/// `(tenant_id, column)` of `table` referencing `(tenant_id, id)` of `refs`, then its validation
/// (the table is new and empty, so it checks nothing).
fn reference(
    table: &str,
    column: &str,
    refs: &str,
    on_delete: OnDelete,
) -> Result<[DdlOp; 2], IdentError> {
    let name = object(table, column, "fk")?;
    Ok([
        DdlOp::AddForeignKey(ForeignKey {
            table: id(table)?,
            name: name.clone(),
            columns: vec![id(TENANT_COLUMN)?, id(column)?],
            ref_table: id(refs)?,
            ref_columns: vec![id(TENANT_COLUMN)?, id("id")?],
            on_delete,
            replace: false,
        }),
        DdlOp::ValidateConstraint {
            table: id(table)?,
            name,
        },
    ])
}

fn blob(app_role: &AppRole) -> Result<Vec<DdlOp>, IdentError> {
    let t = BLOB_TABLE;
    let table = CreateTable {
        table: id(t)?,
        columns: vec![
            column(TENANT_COLUMN, ColumnType::Bigint, true)?,
            identity(t)?,
            column("sha256", ColumnType::Bytea, true)?,
            column("size", ColumnType::Bigint, true)?,
            column("type", ColumnType::Text, true)?,
            column("state", ColumnType::Text, true)?,
            column("reason", ColumnType::Text, false)?,
            column("checked_at", ColumnType::Timestamptz, false)?,
            column("scanner", ColumnType::Text, false)?,
            column("released_by", ColumnType::Bigint, false)?,
            stamp("touched_at")?,
            stamp("created_at")?,
        ],
        primary_key: key(t, "id", &[TENANT_COLUMN, "id"])?,
        checks: vec![
            named(
                t,
                "sha256",
                Check::Octets {
                    column: id("sha256")?,
                    min: SHA256_BYTES,
                    max: SHA256_BYTES,
                },
            )?,
            named(
                t,
                "size",
                Check::AtLeast {
                    column: id("size")?,
                    min: 0,
                },
            )?,
            max_chars(t, "type", TYPE_CHARS_MAX)?,
            one_of(t, "state", &BLOB_STATES)?,
            one_of(t, "reason", &REJECT_REASONS)?,
            max_chars(t, "scanner", 128)?,
        ],
        app_role: app_role.clone(),
    };
    Ok(vec![DdlOp::CreateTable(table), index(t, "sha256", true)?])
}

fn file(app_role: &AppRole) -> Result<Vec<DdlOp>, IdentError> {
    let t = FILE_TABLE;
    let table = CreateTable {
        table: id(t)?,
        columns: vec![
            column(TENANT_COLUMN, ColumnType::Bigint, true)?,
            identity(t)?,
            column("blob_id", ColumnType::Bigint, true)?,
            column("name", ColumnType::Text, true)?,
            column("type", ColumnType::Text, true)?,
            column("model", ColumnType::Text, true)?,
            column("field", ColumnType::Text, true)?,
            column("created_by", ColumnType::Bigint, true)?,
            stamp("created_at")?,
        ],
        primary_key: key(t, "id", &[TENANT_COLUMN, "id"])?,
        checks: vec![
            named(
                t,
                "name",
                Check::Octets {
                    column: id("name")?,
                    min: 1,
                    max: NAME_BYTES_MAX,
                },
            )?,
            max_chars(t, "type", TYPE_CHARS_MAX)?,
            max_chars(t, "model", KEY_CHARS_MAX)?,
            max_chars(t, "field", KEY_CHARS_MAX)?,
        ],
        app_role: app_role.clone(),
    };
    let uploader = DdlOp::CreateIndex(Index {
        name: object(t, "created_by", "ix")?,
        table: id(t)?,
        columns: vec![id(TENANT_COLUMN)?, id("created_by")?, id("id")?],
        unique: false,
        desc_nulls_last: Vec::new(),
    });
    let mut ops = vec![
        DdlOp::CreateTable(table),
        index(t, "blob_id", false)?,
        uploader,
    ];
    ops.extend(reference(t, "blob_id", BLOB_TABLE, OnDelete::Restrict)?);
    Ok(ops)
}

fn derived(app_role: &AppRole) -> Result<Vec<DdlOp>, IdentError> {
    let t = DERIVED_TABLE;
    let table = CreateTable {
        table: id(t)?,
        columns: vec![
            column(TENANT_COLUMN, ColumnType::Bigint, true)?,
            column("blob_id", ColumnType::Bigint, true)?,
            column("kind", ColumnType::Text, true)?,
            column("derived_id", ColumnType::Bigint, true)?,
        ],
        primary_key: key(t, "kind", &[TENANT_COLUMN, "blob_id", "kind"])?,
        checks: vec![max_chars(t, "kind", 64)?],
        app_role: app_role.clone(),
    };
    let mut ops = vec![DdlOp::CreateTable(table), index(t, "derived_id", false)?];
    ops.extend(reference(t, "blob_id", BLOB_TABLE, OnDelete::Cascade)?);
    ops.extend(reference(t, "derived_id", BLOB_TABLE, OnDelete::Restrict)?);
    Ok(ops)
}

/// No foreign key: a trash row outlives its blob row, which the collector deletes when it moves
/// the blob here; the row keeps the object's key until the delete delay has passed.
fn trash(app_role: &AppRole) -> Result<Vec<DdlOp>, IdentError> {
    let t = TRASH_TABLE;
    let table = CreateTable {
        table: id(t)?,
        columns: vec![
            column(TENANT_COLUMN, ColumnType::Bigint, true)?,
            column("blob_id", ColumnType::Bigint, true)?,
            stamp("deleted_at")?,
        ],
        primary_key: key(t, "blob_id", &[TENANT_COLUMN, "blob_id"])?,
        checks: Vec::new(),
        app_role: app_role.clone(),
    };
    Ok(vec![
        DdlOp::CreateTable(table),
        index(t, "deleted_at", false)?,
    ])
}

/// The ops that create the four tables, granting DML to `app_role`, in dependency order.
///
/// # Errors
/// Never in practice: every name is a constant the tests prove valid.
pub fn tables(app_role: &AppRole) -> Result<Vec<DdlOp>, IdentError> {
    let mut ops = blob(app_role)?;
    ops.extend(file(app_role)?);
    ops.extend(derived(app_role)?);
    ops.extend(trash(app_role)?);
    Ok(ops)
}

#[cfg(test)]
mod tests;

// Appended: the upload statements (docs/decisions.md 7.8 "The upload path").
pub mod blobs;
