//! Stored secrets' tables and fixed statements (docs/decisions.md 7.6 "Storage", "Opening"), in the
//! framework migration `sql-0005-secrets`. The sealing itself is zn-secret's; this module holds only
//! the SQL (CLAUDE.md rule 7), next to its tables, as [`crate::request_key`] does.
//!
//! - `zn_tenant_key (tenant_id, version, wrapped, master_version, created_at)`: a tenant's data keys,
//!   only wrapped. [`ensure_key`] inserts version 1 when the tenant has none and returns the newest.
//!   Append-only for the application role since `sql-0006-secret-keys-append-only`
//!   ([`keys_append_only`]): it reads and adds keys, never changes or removes one. The control
//!   table `zn_secret_check` is append-only for the control role since
//!   `sql-0007-secret-check-append-only` ([`check_append_only`]).
//! - `zn_secret (tenant_id, name, origins, uses, sealed, key_version, set_at, set_by)`: the values,
//!   sealed; `(tenant_id, key_version)` references the data key (composite, restricted: a data key
//!   is kept while a secret uses it). [`set`] upserts one, [`delete`] removes one, [`Db::secrets`]
//!   pages the names by keyset and never selects `sealed` (values are write-only), and [`fetch`]
//!   reads the sealed rows of a set of names with their data keys in one statement, for the claim
//!   of a call job (a later slice): the same one statement for 1 name and 100.
//! - `zn_secret_check (slot, master_version, check_value, created_at)`: a control table holding the
//!   key check value of the one master key version in use ([`crate::control::Control::secret_check`];
//!   its key `slot` may only be `current` until rotation keys it by version). It holds no tenant
//!   data (CLAUDE.md rule 8 is untouched) and the application role cannot reach it.
//!
//! Both tenant tables have FORCE row-level security with the one tenant policy; `tenant_id` leads
//! every key and index. Bytes cross as hex text, as the request keys' do; origins and uses as JSON
//! arrays of strings (canonical, sorted: zn-secret binds them into the seal, so an edit here
//! without the key makes the open fail).

use serde_json::Value as Json;

use crate::IdentError;
use crate::db::{Answer, Db, Fixed};
use crate::ddl::{
    AppRole, Check, Column, ColumnType, CreateControlTable, CreateTable, DdlOp, DefaultExpr,
    ForeignKey, FrameworkMigration, Index, Literal, NamedCheck, OnDelete, PrimaryKey, SqlText,
    TENANT_COLUMN, TableColumn,
};
use crate::error::DbError;
use crate::ident::Ident;
use crate::query::{Statement, TenantId, Value};

/// The data keys.
pub const KEY_TABLE: &str = "zn_tenant_key";
/// The sealed values.
pub const SECRET_TABLE: &str = "zn_secret";
/// The key check values (a control table).
pub const CHECK_TABLE: &str = "zn_secret_check";
/// The migration that creates the three.
pub const MIGRATION: &str = "sql-0005-secrets";
/// The migration that makes the data keys append-only for the application role: it keeps reading
/// and adding them, never changing or removing one (docs/decisions.md 7.6 "As built, P1 fixes").
pub const KEYS_APPEND_ONLY_MIGRATION: &str = "sql-0006-secret-keys-append-only";
/// The one key of the check table's row (one master key version is checked until rotation).
pub const CHECK_SLOT: &str = "current";
/// The longest name the table holds.
pub const NAME_BYTES_MAX: u32 = 255;
/// The largest sealed value the table holds: a 64 KiB value and the format's 29 bytes.
pub const SEALED_BYTES_MAX: u32 = 65_536 + 29;
/// The longest `set_by` the table holds.
pub const SET_BY_BYTES_MAX: u32 = 512;
/// The most secrets one [`Db::secrets`] page returns (review 2026-12-19: refused above, never cut).
pub const MAX_SECRETS_LIMIT: u32 = 10_000;
/// The migration that makes the check table append-only for the control role (review
/// 2026-12-19): it keeps storing and reading the check, never changing or removing it.
pub const CHECK_APPEND_ONLY_MIGRATION: &str = "sql-0007-secret-check-append-only";

/// A tenant's data key as stored.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredKey {
    pub version: i64,
    pub wrapped: Vec<u8>,
    pub master_version: i64,
}

impl std::fmt::Debug for StoredKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredKey")
            .field("version", &self.version)
            .field("wrapped_bytes", &self.wrapped.len())
            .field("master_version", &self.master_version)
            .finish()
    }
}

/// A secret to store: everything sealed and canonical already.
#[derive(Clone, PartialEq, Eq)]
pub struct SetSecret<'a> {
    pub tenant: TenantId,
    pub name: &'a str,
    pub origins: &'a [String],
    pub uses: &'a [String],
    pub sealed: &'a [u8],
    pub key_version: i64,
    /// Who set it: the operator (`$USER on host`) or, later, the user.
    pub set_by: &'a str,
}

impl std::fmt::Debug for SetSecret<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetSecret")
            .field("tenant", &self.tenant)
            .field("name", &self.name)
            .field("origins", &self.origins)
            .field("uses", &self.uses)
            .field("sealed_bytes", &self.sealed.len())
            .field("key_version", &self.key_version)
            .field("set_by", &self.set_by)
            .finish()
    }
}

/// One entry of the list: never the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub name: String,
    pub origins: Vec<String>,
    pub uses: Vec<String>,
    /// RFC 3339.
    pub set_at: String,
    pub set_by: String,
}

/// One page of the list, by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub items: Vec<Listed>,
    /// More names sort after the last one: ask again with it as `after`.
    pub more: bool,
}

/// A sealed row and its data key, for the open at send time.
#[derive(Clone, PartialEq, Eq)]
pub struct Fetched {
    pub name: String,
    pub origins: Vec<String>,
    pub uses: Vec<String>,
    pub sealed: Vec<u8>,
    pub key: StoredKey,
}

impl std::fmt::Debug for Fetched {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fetched")
            .field("name", &self.name)
            .field("origins", &self.origins)
            .field("uses", &self.uses)
            .field("sealed_bytes", &self.sealed.len())
            .field("key", &self.key)
            .finish()
    }
}

/// Version 1 of the tenant's data key when it has none, then the newest key. The insert's own row
/// and the existing one are read in the same statement (its snapshot does not show the insert, so
/// exactly one side answers); a racing first insert committed meanwhile answers no row, and the
/// caller asks again once.
const ENSURE_KEY: &str = "WITH i AS (INSERT INTO \"zn_tenant_key\" (\"tenant_id\", \"version\", \
     \"wrapped\", \"master_version\") SELECT $1::int8, 1, $2::bytea, $3::int8 \
     WHERE NOT EXISTS (SELECT 1 FROM \"zn_tenant_key\" AS e WHERE e.\"tenant_id\" = $1::int8) \
     ON CONFLICT (\"tenant_id\", \"version\") DO NOTHING \
     RETURNING \"version\", \"wrapped\", \"master_version\") \
     SELECT i.\"version\", encode(i.\"wrapped\", 'hex'), i.\"master_version\" FROM i \
     UNION ALL SELECT c.\"version\", c.\"wrapped\", c.\"master_version\" FROM \
     (SELECT k.\"version\", encode(k.\"wrapped\", 'hex') AS \"wrapped\", k.\"master_version\" \
     FROM \"zn_tenant_key\" AS k WHERE k.\"tenant_id\" = $1::int8 \
     ORDER BY k.\"version\" DESC LIMIT 1) AS c";

/// One secret, inserted or replaced whole: setting the same name twice leaves one row.
const SET: &str = "INSERT INTO \"zn_secret\" AS s (\"tenant_id\", \"name\", \"origins\", \"uses\", \
     \"sealed\", \"key_version\", \"set_at\", \"set_by\") VALUES ($1::int8, $2::text, $3::jsonb, \
     $4::jsonb, $5::bytea, $6::int8, now(), $7::text) ON CONFLICT (\"tenant_id\", \"name\") \
     DO UPDATE SET \"origins\" = EXCLUDED.\"origins\", \"uses\" = EXCLUDED.\"uses\", \
     \"sealed\" = EXCLUDED.\"sealed\", \"key_version\" = EXCLUDED.\"key_version\", \
     \"set_at\" = EXCLUDED.\"set_at\", \"set_by\" = EXCLUDED.\"set_by\"";

/// Deletes the row and raises the missing verdict (`ZNV01`, through `zn_guard`) when there was
/// none, so the audit record pushed after it in the same wave never commits for a delete that did
/// nothing (docs/decisions.md 7.7 "Round trips and ordering").
const DELETE: &str = "WITH d AS (DELETE FROM \"zn_secret\" AS s WHERE s.\"tenant_id\" = $1::int8 \
     AND s.\"name\" = $2::text RETURNING 1) SELECT zn_guard(CASE WHEN EXISTS (SELECT FROM d) \
     THEN '{}'::int8[] ELSE ARRAY[0]::int8[] END, 'ZNV01', 0, 0)";

/// One keyset page of names after `$2`, at most `$3` rows, with the tenant set in the statement (as
/// every scoped read). `sealed` is never selected here.
const LIST: &str = "SELECT \"zn$q\".* FROM (SELECT set_config('zn.tenant_id', ($1::int8)::text, \
     true) AS \"t\") AS \"zn$t\" CROSS JOIN LATERAL (SELECT s.\"name\", s.\"origins\", s.\"uses\", \
     s.\"set_at\", s.\"set_by\" FROM \"zn_secret\" AS s WHERE \"zn$t\".\"t\" IS NOT NULL \
     AND s.\"tenant_id\" = $1::int8 AND s.\"name\" > $2::text ORDER BY s.\"name\" LIMIT $3::int8 \
     OFFSET 0) AS \"zn$q\"";

/// The sealed rows of the names in `$2` (a JSON array) with their data keys, through the primary
/// key: one statement whatever the number of names.
const FETCH: &str = "SELECT s.\"name\", s.\"origins\", s.\"uses\", encode(s.\"sealed\", 'hex'), \
     s.\"key_version\", encode(k.\"wrapped\", 'hex'), k.\"master_version\" FROM \"zn_secret\" AS s \
     JOIN \"zn_tenant_key\" AS k ON k.\"tenant_id\" = s.\"tenant_id\" AND k.\"version\" = s.\"key_version\" \
     WHERE s.\"tenant_id\" = $1::int8 AND s.\"name\" = ANY (ARRAY(SELECT jsonb_array_elements_text($2::jsonb))) \
     ORDER BY s.\"name\"";

/// `\x` and the lowercase hex of `bytes`: the text form `bytea` input reads.
pub(crate) fn bytea(bytes: &[u8]) -> Value {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(2 + 2 * bytes.len());
    out.push_str("\\x");
    for b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    Value::Text(out)
}

/// The bytes of hex `text` (`encode(.., 'hex')`, lowercase).
pub(crate) fn unhex(text: &str, what: &str) -> Result<Vec<u8>, DbError> {
    let bad = || DbError::Decode(format!("a {what} is not hex"));
    let nibble = |c: u8| {
        char::from(c)
            .to_digit(16)
            .and_then(|d| u8::try_from(d).ok())
    };
    let (pairs, rest) = text.as_bytes().as_chunks::<2>();
    if !rest.is_empty() {
        return Err(bad());
    }
    pairs
        .iter()
        .map(|[a, b]| match (nibble(*a), nibble(*b)) {
            (Some(hi), Some(lo)) => Ok(hi << 4 | lo),
            _ => Err(bad()),
        })
        .collect()
}

fn strings(items: &[String]) -> Value {
    Value::Json(Json::Array(
        items.iter().cloned().map(Json::String).collect(),
    ))
}

fn shape(what: &str) -> DbError {
    DbError::Decode(format!("a {what} row has another shape"))
}

/// The strings of a stored JSON array.
fn list_of(value: &Json, what: &str) -> Result<Vec<String>, DbError> {
    let Json::Array(items) = value else {
        return Err(shape(what));
    };
    items
        .iter()
        .map(|i| i.as_str().map(str::to_owned).ok_or_else(|| shape(what)))
        .collect()
}

/// The statement that makes sure `tenant` has a data key and returns its newest: it stores
/// `wrapped` (made under `master_version`) as version 1 only when the tenant has none. Read its
/// answer with [`ensured`].
#[must_use]
pub fn ensure_key(tenant: TenantId, wrapped: &[u8], master_version: i64) -> Fixed {
    Fixed {
        tenant,
        statement: Statement {
            sql: ENSURE_KEY.to_owned(),
            params: vec![
                Some(Value::Int(tenant.0)),
                Some(bytea(wrapped)),
                Some(Value::Int(master_version)),
            ],
        },
        rows: true,
        what: "secret data key",
        audit: None,
    }
}

/// The key an [`ensure_key`] answered; `None` when a racing first insert hid it (ask again).
///
/// # Errors
/// `ZN-S322` for another shape.
pub fn ensured(answer: Option<&Answer>) -> Result<Option<StoredKey>, DbError> {
    let Some(Answer::Rows(rows)) = answer else {
        return Err(shape("secret data key"));
    };
    match rows.as_slice() {
        [] => Ok(None),
        [row] => stored_key(row).map(Some),
        _ => Err(shape("secret data key")),
    }
}

fn stored_key(row: &[Option<Value>]) -> Result<StoredKey, DbError> {
    let [
        Some(Value::Int(version)),
        Some(Value::Text(wrapped)),
        Some(Value::Int(master_version)),
    ] = row
    else {
        return Err(shape("secret data key"));
    };
    Ok(StoredKey {
        version: *version,
        wrapped: unhex(wrapped, "wrapped data key")?,
        master_version: *master_version,
    })
}

/// The statement that stores `secret` (an affected-row count of 1).
#[must_use]
pub fn set(secret: &SetSecret<'_>) -> Fixed {
    Fixed {
        tenant: secret.tenant,
        statement: Statement {
            sql: SET.to_owned(),
            params: vec![
                Some(Value::Int(secret.tenant.0)),
                Some(Value::Text(secret.name.to_owned())),
                Some(strings(secret.origins)),
                Some(strings(secret.uses)),
                Some(bytea(secret.sealed)),
                Some(Value::Int(secret.key_version)),
                Some(Value::Text(secret.set_by.to_owned())),
            ],
        },
        rows: false,
        what: "secret set",
        audit: None,
    }
}

/// The statement that deletes `tenant`'s secret `name`: one row answered when it was deleted, the
/// missing verdict ([`crate::DbError::Verdict`] with [`crate::query::Verdict::Missing`]) when there
/// was none.
#[must_use]
pub fn delete(tenant: TenantId, name: &str) -> Fixed {
    Fixed {
        tenant,
        statement: Statement {
            sql: DELETE.to_owned(),
            params: vec![
                Some(Value::Int(tenant.0)),
                Some(Value::Text(name.to_owned())),
            ],
        },
        rows: true,
        what: "secret delete",
        audit: None,
    }
}

/// The statement that reads the sealed rows of `names` (distinct) with their data keys; a name
/// with no secret is simply absent. Read its answer with [`fetched`]. No cap here (CLAUDE.md rule
/// 18): the caller bounds the names by its own unit (a call claim by its batch limits), and they
/// travel as one JSON parameter, which Postgres bounds itself (docs/decisions.md 7.6 "As built").
#[must_use]
pub fn fetch(tenant: TenantId, names: &[String]) -> Fixed {
    Fixed {
        tenant,
        statement: Statement {
            sql: FETCH.to_owned(),
            params: vec![Some(Value::Int(tenant.0)), Some(strings(names))],
        },
        rows: true,
        what: "secret fetch",
        audit: None,
    }
}

/// The rows a [`fetch`] answered, by name.
///
/// # Errors
/// `ZN-S322` for another shape.
pub fn fetched(answer: Option<&Answer>) -> Result<Vec<Fetched>, DbError> {
    let Some(Answer::Rows(rows)) = answer else {
        return Err(shape("secret fetch"));
    };
    rows.iter()
        .map(|row| {
            let [
                Some(Value::Text(name)),
                Some(Value::Json(origins)),
                Some(Value::Json(uses)),
                Some(Value::Text(sealed)),
                Some(Value::Int(version)),
                Some(Value::Text(wrapped)),
                Some(Value::Int(master_version)),
            ] = row.as_slice()
            else {
                return Err(shape("secret fetch"));
            };
            Ok(Fetched {
                name: name.clone(),
                origins: list_of(origins, "secret fetch")?,
                uses: list_of(uses, "secret fetch")?,
                sealed: unhex(sealed, "sealed value")?,
                key: StoredKey {
                    version: *version,
                    wrapped: unhex(wrapped, "wrapped data key")?,
                    master_version: *master_version,
                },
            })
        })
        .collect()
}

impl Db {
    /// One page of `tenant`'s secrets by name: at most `limit` (1 to [`MAX_SECRETS_LIMIT`]) names
    /// after `after` (`""` for the first page), with `more` when another page follows. Never the
    /// values. One statement on a reader.
    ///
    /// # Errors
    /// `ZN-S390` (nothing sent) when `limit` is outside `1..=`[`MAX_SECRETS_LIMIT`]; `ZN-S320`,
    /// `ZN-S321`; `ZN-S322` for another shape.
    pub async fn secrets(
        &self,
        tenant: TenantId,
        after: &str,
        limit: u32,
    ) -> Result<Page, DbError> {
        if !(1..=MAX_SECRETS_LIMIT).contains(&limit) {
            return Err(DbError::Listing {
                what: "secrets limit",
                asked: limit,
                min: 1,
                max: MAX_SECRETS_LIMIT,
            });
        }
        let st = Statement {
            sql: LIST.to_owned(),
            params: vec![
                Some(Value::Int(tenant.0)),
                Some(Value::Text(after.to_owned())),
                // One row more than the page tells whether another follows.
                Some(Value::Int(i64::from(limit) + 1)),
            ],
        };
        let rows = self.run_read(&st).await?;
        let mut items = rows
            .iter()
            .map(|row| {
                let [
                    Some(Value::Text(name)),
                    Some(Value::Json(origins)),
                    Some(Value::Json(uses)),
                    Some(Value::Timestamp(set_at)),
                    Some(Value::Text(set_by)),
                ] = row.as_slice()
                else {
                    return Err(shape("secret list"));
                };
                Ok(Listed {
                    name: name.clone(),
                    origins: list_of(origins, "secret list")?,
                    uses: list_of(uses, "secret list")?,
                    set_at: set_at.clone(),
                    set_by: set_by.clone(),
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let more = items.len() > usize::try_from(limit).unwrap_or(usize::MAX);
        items.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        Ok(Page { items, more })
    }
}

fn id(name: &str) -> Result<Ident, IdentError> {
    Ident::new(name)
}

/// `<table>__<subject>__<kind>`, as `zn_engine::physical::object_name` names it.
fn object(table: &str, subject: &str, kind: &str) -> Result<Ident, IdentError> {
    id(&format!("{table}__{subject}__{kind}"))
}

fn column(name: &str, ty: ColumnType) -> Result<TableColumn, IdentError> {
    Ok(TableColumn::Plain(Column {
        name: id(name)?,
        ty,
        not_null: true,
        default: None,
    }))
}

fn created_at(name: &str) -> Result<TableColumn, IdentError> {
    Ok(TableColumn::Plain(Column {
        name: id(name)?,
        ty: ColumnType::Timestamptz,
        not_null: true,
        default: Some(DefaultExpr::Now),
    }))
}

fn octets(table: &str, name: &str, min: u32, max: u32) -> Result<NamedCheck, IdentError> {
    Ok(NamedCheck {
        name: object(table, name, "ck")?,
        check: Check::Octets {
            column: id(name)?,
            min,
            max,
        },
    })
}

/// The ops of `sql-0005-secrets`: the two tenant tables (FORCE RLS, DML to `app_role`), the
/// composite foreign key from a secret to its data key and its index, and the check table granted
/// to `control_role` only.
///
/// # Errors
/// Never in practice: every name is a constant the tests prove valid.
pub fn tables(app_role: &AppRole, control_role: &AppRole) -> Result<Vec<DdlOp>, IdentError> {
    // The smallest sealed value: the format's id, nonce and tag around one byte.
    let sealed_min = 1 + 12 + 16 + 1;
    let keys = CreateTable {
        table: id(KEY_TABLE)?,
        columns: vec![
            column(TENANT_COLUMN, ColumnType::Bigint)?,
            column("version", ColumnType::Bigint)?,
            column("wrapped", ColumnType::Bytea)?,
            column("master_version", ColumnType::Bigint)?,
            created_at("created_at")?,
        ],
        primary_key: PrimaryKey {
            name: object(KEY_TABLE, "version", "pk")?,
            columns: vec![id(TENANT_COLUMN)?, id("version")?],
        },
        // A wrapped 32-byte key is exactly the format's 29 bytes more.
        checks: vec![octets(KEY_TABLE, "wrapped", 61, 61)?],
        app_role: app_role.clone(),
    };
    let secrets = CreateTable {
        table: id(SECRET_TABLE)?,
        columns: vec![
            column(TENANT_COLUMN, ColumnType::Bigint)?,
            column("name", ColumnType::Text)?,
            column("origins", ColumnType::Jsonb)?,
            column("uses", ColumnType::Jsonb)?,
            column("sealed", ColumnType::Bytea)?,
            column("key_version", ColumnType::Bigint)?,
            column("set_at", ColumnType::Timestamptz)?,
            column("set_by", ColumnType::Text)?,
        ],
        primary_key: PrimaryKey {
            name: object(SECRET_TABLE, "name", "pk")?,
            columns: vec![id(TENANT_COLUMN)?, id("name")?],
        },
        checks: vec![
            octets(SECRET_TABLE, "name", 1, NAME_BYTES_MAX)?,
            octets(SECRET_TABLE, "sealed", sealed_min, SEALED_BYTES_MAX)?,
            octets(SECRET_TABLE, "set_by", 1, SET_BY_BYTES_MAX)?,
        ],
        app_role: app_role.clone(),
    };
    let fk = object(SECRET_TABLE, "key_version", "fk")?;
    // One row until rotation exists (slice 3 keys it by version): `slot` is its key and may only
    // be `current`, so two first starts with different versions cannot both store a check.
    // `SqlText::new` refuses only a NUL byte; the constant has none (a test reads the DDL).
    let current = SqlText::new(CHECK_SLOT);
    let check = CreateControlTable {
        table: id(CHECK_TABLE)?,
        columns: vec![
            TableColumn::Plain(Column {
                name: id("slot")?,
                ty: ColumnType::Text,
                not_null: true,
                default: current
                    .clone()
                    .map(|t| DefaultExpr::Value(Literal::Text(t))),
            }),
            column("master_version", ColumnType::Bigint)?,
            column("check_value", ColumnType::Bytea)?,
            created_at("created_at")?,
        ],
        primary_key: PrimaryKey {
            name: object(CHECK_TABLE, "slot", "pk")?,
            columns: vec![id("slot")?],
        },
        checks: vec![
            NamedCheck {
                name: object(CHECK_TABLE, "slot", "ck")?,
                check: Check::OneOf {
                    column: id("slot")?,
                    values: current.into_iter().collect(),
                },
            },
            octets(CHECK_TABLE, "check_value", 1, 1024)?,
        ],
        control_role: Some(control_role.clone()),
    };
    Ok(vec![
        DdlOp::CreateTable(keys),
        DdlOp::CreateTable(secrets),
        DdlOp::CreateIndex(Index {
            name: object(SECRET_TABLE, "key_version", "ix")?,
            table: id(SECRET_TABLE)?,
            columns: vec![id(TENANT_COLUMN)?, id("key_version")?],
            unique: false,
            desc_nulls_last: Vec::new(),
        }),
        DdlOp::AddForeignKey(ForeignKey {
            table: id(SECRET_TABLE)?,
            name: fk.clone(),
            columns: vec![id(TENANT_COLUMN)?, id("key_version")?],
            ref_table: id(KEY_TABLE)?,
            ref_columns: vec![id(TENANT_COLUMN)?, id("version")?],
            on_delete: OnDelete::Restrict,
            replace: false,
        }),
        DdlOp::ValidateConstraint {
            table: id(SECRET_TABLE)?,
            name: fk,
        },
        DdlOp::CreateControlTable(check),
    ])
}

/// zn-sql's secrets migrations, in order: `sql-0005-secrets` ([`tables`]), then
/// `sql-0006-secret-keys-append-only` ([`keys_append_only`]), then
/// `sql-0007-secret-check-append-only` ([`check_append_only`]).
///
/// # Errors
/// Never in practice (see [`tables`]).
pub fn framework_migrations(
    app_role: &AppRole,
    control_role: &AppRole,
) -> Result<Vec<FrameworkMigration>, IdentError> {
    Ok(vec![
        FrameworkMigration {
            id: MIGRATION,
            ops: tables(app_role, control_role)?,
        },
        FrameworkMigration {
            id: KEYS_APPEND_ONLY_MIGRATION,
            ops: keys_append_only(app_role)?,
        },
        FrameworkMigration {
            id: CHECK_APPEND_ONLY_MIGRATION,
            ops: check_append_only(control_role)?,
        },
    ])
}

/// The ops of `sql-0006-secret-keys-append-only`: `UPDATE` and `DELETE` on `zn_tenant_key` revoked
/// from `app_role`. The application path only adds a data key ([`ensure_key`]: `ON CONFLICT DO
/// NOTHING`, which needs no `UPDATE`) and reads them, so a leaked application credential or a
/// sandbox escape can no longer overwrite or remove a tenant's wrapped key, which would destroy
/// every secret sealed under it. Rewrapping (master key rotation) and removing a data key (a tenant
/// deleted, an old version no secret uses) run on the owner connection of `zn maintain`. `zn_secret`
/// keeps both: a set replaces a value whole (an upsert), a delete removes one, and a data key
/// rotation re-seals rows in place (docs/decisions.md 7.6 "As built, P1 fixes").
///
/// # Errors
/// Never in practice: the name is a constant.
pub fn keys_append_only(app_role: &AppRole) -> Result<Vec<DdlOp>, IdentError> {
    Ok(vec![DdlOp::AppendOnly {
        table: id(KEY_TABLE)?,
        app_role: app_role.clone(),
    }])
}

// ── The check table append-only for the control role | review 2026-12-19 ──

/// The ops of `sql-0007-secret-check-append-only`: `UPDATE` and `DELETE` on `zn_secret_check`
/// revoked from `control_role`. The start only stores the check once (`ON CONFLICT DO NOTHING`,
/// which needs no `UPDATE`) and reads it, so a leaked control credential can no longer overwrite or
/// wipe it, which would refuse every later start with `ZN-G846` (or let a wrong key be checked in).
/// Rotation, when it comes, runs on the owner connection (docs/decisions.md 7.6). Risk R0: a revoke.
///
/// # Errors
/// Never in practice: the name is a constant.
pub fn check_append_only(control_role: &AppRole) -> Result<Vec<DdlOp>, IdentError> {
    Ok(vec![DdlOp::AppendOnly {
        table: id(CHECK_TABLE)?,
        app_role: control_role.clone(),
    }])
}

#[cfg(test)]
mod tests;
