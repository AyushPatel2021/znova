//! The framework tables of the install executor and their migrations (`docs/decisions.md` 5 and 7.1).
//!
//! - `zn_schema_release` and `zn_flag` (control tables, owner only; `zn_sql::control::release_tables`):
//!   the installed schema of the database, one row per applied plan, and the `dev` flag.
//! - `zn_module` (tenant-scoped): what each tenant has installed, one row per (tenant, module):
//!   `version`, `manifest_sha256` (of the manifest as installed), `installed` (the tenant's record of the
//!   manifest, `zn_schema::installed_after`), `logic_sha256` (null without logic) and `installed_at`.
//!   The tenant's data steps (role records, recomputes) compare against it.
//! - `zn_module_step` (tenant-scoped): the progress of a data step still running for a tenant, keyed
//!   `(tenant_id, module, step)`, with the last id done (`cursor`). Written in the same transaction as
//!   each batch, so a stopped run resumes after the last batch that committed; removed when the module's
//!   steps are done.
//!
//! - `zn_module_data` (tenant-scoped): the shipped records each tenant has, see [`DATA_TABLE`].
//! - `zn_tenant_hold` (tenant-scoped): a tenant held after its shipped data failed, see
//!   [`HOLD_TABLE`].
//! - `zn_tenant_hold_release` (tenant-scoped): the audit record of each hold an operator released
//!   (`zn tenant release`), see [`RELEASE_TABLE`].
//! - `zn_tenant_sync` (control table, owner only; `zn_sql::control::sync_table`): the target each
//!   tenant last finished, so a run skips the tenants already there ([`crate::sync`]).
//! - `zn_relaxed_column` and `zn_relaxed_mark` (control tables, owner only;
//!   `zn_sql::control::relaxed_tables`): the columns a run made nullable, which servers of the
//!   release before it read, and the newest release when a framework with that view last ran
//!   ([`RELAXED_MIGRATION`]).
//!
//! The tenant tables lead every key with `tenant_id`, force row-level security and grant DML to the
//! application role, like module tables; they have an `id` identity column because the query model
//! keys updates and deletes on `id`.

use zn_sql::Ident;
use zn_sql::IdentError;
use zn_sql::control::{release_tables, sync_table};
use zn_sql::ddl::{
    AppRole, Column, ColumnType, CreateTable, DdlOp, DefaultExpr, FrameworkMigration, Generated,
    Identity, PrimaryKey, TENANT_COLUMN, TableColumn,
};

/// `zn_module`.
pub const MODULE_TABLE: &str = "zn_module";
/// `zn_module_step`.
pub const STEP_TABLE: &str = "zn_module_step";

/// Every name the tenant tables use, validated once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Names {
    pub module_table: Ident,
    pub step_table: Ident,
    pub id: Ident,
    pub tenant: Ident,
    pub module: Ident,
    pub version: Ident,
    pub manifest_sha256: Ident,
    pub installed: Ident,
    pub logic_sha256: Ident,
    pub installed_at: Ident,
    pub step: Ident,
    pub cursor: Ident,
    /// The alias of every statement on these tables.
    pub m: Ident,
}

impl Names {
    pub(crate) fn new() -> Result<Self, IdentError> {
        Ok(Self {
            module_table: Ident::new(MODULE_TABLE)?,
            step_table: Ident::new(STEP_TABLE)?,
            id: Ident::new("id")?,
            tenant: Ident::new(TENANT_COLUMN)?,
            module: Ident::new("module")?,
            version: Ident::new("version")?,
            manifest_sha256: Ident::new("manifest_sha256")?,
            installed: Ident::new("installed")?,
            logic_sha256: Ident::new("logic_sha256")?,
            installed_at: Ident::new("installed_at")?,
            step: Ident::new("step")?,
            cursor: Ident::new("cursor")?,
            m: Ident::new("m")?,
        })
    }
}

fn plain(name: &Ident, ty: ColumnType, not_null: bool) -> TableColumn {
    TableColumn::Plain(Column {
        name: name.clone(),
        ty,
        not_null,
        default: None,
    })
}

fn object(table: &Ident, subject: &str, kind: &str) -> Result<Ident, IdentError> {
    Ident::new(&format!("{}__{subject}__{kind}", table.as_str()))
}

fn identity(table: &Ident, n: &Names) -> Result<TableColumn, IdentError> {
    Ok(TableColumn::Identity(Identity {
        column: n.id.clone(),
        sequence: object(table, "id", "seq")?,
        start: 1,
        generated: Generated::Always,
    }))
}

fn module_tables(n: &Names, app_role: &AppRole) -> Result<Vec<DdlOp>, IdentError> {
    let t = &n.module_table;
    let modules = CreateTable {
        table: t.clone(),
        columns: vec![
            identity(t, n)?,
            plain(&n.tenant, ColumnType::Bigint, true),
            plain(&n.module, ColumnType::Text, true),
            plain(&n.version, ColumnType::Text, true),
            plain(&n.manifest_sha256, ColumnType::Text, true),
            plain(&n.installed, ColumnType::Jsonb, true),
            plain(&n.logic_sha256, ColumnType::Text, false),
            TableColumn::Plain(Column {
                name: n.installed_at.clone(),
                ty: ColumnType::Timestamptz,
                not_null: true,
                default: Some(DefaultExpr::Now),
            }),
        ],
        primary_key: PrimaryKey {
            name: object(t, "module", "pk")?,
            columns: vec![n.tenant.clone(), n.module.clone()],
        },
        checks: vec![],
        app_role: app_role.clone(),
    };
    let s = &n.step_table;
    let steps = CreateTable {
        table: s.clone(),
        columns: vec![
            identity(s, n)?,
            plain(&n.tenant, ColumnType::Bigint, true),
            plain(&n.module, ColumnType::Text, true),
            plain(&n.step, ColumnType::Text, true),
            plain(&n.cursor, ColumnType::Bigint, true),
        ],
        primary_key: PrimaryKey {
            name: object(s, "step", "pk")?,
            columns: vec![n.tenant.clone(), n.module.clone(), n.step.clone()],
        },
        checks: vec![],
        app_role: app_role.clone(),
    };
    Ok(vec![DdlOp::CreateTable(modules), DdlOp::CreateTable(steps)])
}

/// The migrations that create this crate's tables, in order, granting DML on the tenant tables to
/// `app_role`. The server's framework-migration runner applies each id once, after the server's and
/// zn-auth's lists.
///
/// # Errors
/// Never in practice: every name is a constant the tests prove valid.
pub fn framework_migrations(app_role: &AppRole) -> Result<Vec<FrameworkMigration>, IdentError> {
    let n = Names::new()?;
    Ok(vec![
        FrameworkMigration {
            id: RELEASE_MIGRATION,
            ops: release_tables()?,
        },
        FrameworkMigration {
            id: "install-0002-module",
            ops: module_tables(&n, app_role)?,
        },
        FrameworkMigration {
            id: "install-0003-data",
            ops: vec![data_table(app_role)?],
        },
        FrameworkMigration {
            id: "install-0004-hold",
            ops: vec![hold_table(app_role)?],
        },
        FrameworkMigration {
            id: "install-0005-sync",
            ops: vec![sync_table()?],
        },
        FrameworkMigration {
            id: HOLD_RELEASE_MIGRATION,
            ops: hold_release(app_role)?,
        },
        FrameworkMigration {
            id: RELAXED_MIGRATION,
            ops: zn_sql::control::relaxed_tables()?,
        },
        // Every tenant table with a `file` field references `zn_file`, so the filestore's tables
        // come before any plan does (docs/decisions.md 7.8).
        FrameworkMigration {
            id: zn_sql::files::MIGRATION,
            ops: zn_sql::files::tables(app_role)?,
        },
        // Which framework recorded each release, so the installed numbered fields' indexes are
        // built once (docs/decisions.md 7.17 part 4, #573).
        FrameworkMigration {
            id: NUMBERED_MIGRATION,
            ops: zn_sql::control::migrator::release_numbered_column()?,
        },
        // Every write to a module table and every shipped load checks that its records are not
        // being deleted by a delete job, so the delete jobs' tables come before any plan does
        // (docs/decisions.md 2.2 "Deletes too big for one request").
        FrameworkMigration {
            id: zn_sql::cascade::MIGRATION,
            ops: zn_sql::cascade::tables(app_role)?,
        },
        // The key of the target each release was recorded for, so a tenant already up to date
        // with it is never behind it (docs/decisions.md 5 "A contract waits for every tenant of
        // its release", #849).
        FrameworkMigration {
            id: RELEASE_SYNC_MIGRATION,
            ops: zn_sql::control::migrator::release_sync_column()?,
        },
        // Which framework's ids each release made, so the release before still reads the state
        // (docs/decisions.md 5 "Ids generated always", #754).
        FrameworkMigration {
            id: IDS_MIGRATION,
            ops: zn_sql::control::migrator::release_ids_column()?,
        },
        // The steps each release recorded, so the release before still reads the state
        // (docs/decisions.md 5 "The install executor", #985).
        FrameworkMigration {
            id: STEPS_MIGRATION,
            ops: zn_sql::control::migrator::release_steps_column()?,
        },
        // The bridges each release holds and its required columns without a `NOT NULL`, so the
        // release before still reads the state (docs/decisions.md 5 "A held bridge", #1083).
        FrameworkMigration {
            id: HELD_MIGRATION,
            ops: zn_sql::control::migrator::release_held_columns()?,
        },
    ])
}

/// `zn_module_data`.
pub const DATA_TABLE: &str = "zn_module_data";

/// The names of `zn_module_data`, validated once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DataNames {
    pub table: Ident,
    pub id: Ident,
    pub tenant: Ident,
    pub module: Ident,
    pub model: Ident,
    pub key: Ident,
    pub kind: Ident,
    pub record: Ident,
    pub shipped: Ident,
    pub retired_at: Ident,
    pub loaded_at: Ident,
    /// The alias of every statement on the table.
    pub d: Ident,
}

impl DataNames {
    pub(crate) fn new() -> Result<Self, IdentError> {
        Ok(Self {
            table: Ident::new(DATA_TABLE)?,
            id: Ident::new("id")?,
            tenant: Ident::new(TENANT_COLUMN)?,
            module: Ident::new("module")?,
            model: Ident::new("model")?,
            key: Ident::new("key")?,
            kind: Ident::new("kind")?,
            record: Ident::new("record")?,
            shipped: Ident::new("shipped")?,
            retired_at: Ident::new("retired_at")?,
            loaded_at: Ident::new("loaded_at")?,
            d: Ident::new("d")?,
        })
    }
}

/// `zn_module_data` (tenant-scoped, `docs/decisions.md` 5 "Shipped data"): one row per shipped record
/// a tenant has, keyed `(tenant_id, module, model, key)`: `model` is the model's stable id (a renamed
/// model keeps its records), `kind` `data` or `demo`, `record` the record's id, `shipped` the values
/// last shipped by field stable id (in the file's encoding), `retired_at` set once the key left the
/// files (the record stays).
fn data_table(app_role: &AppRole) -> Result<DdlOp, IdentError> {
    let n = DataNames::new()?;
    let t = &n.table;
    let ids = Names::new()?;
    Ok(DdlOp::CreateTable(CreateTable {
        table: t.clone(),
        columns: vec![
            identity(t, &ids)?,
            plain(&n.tenant, ColumnType::Bigint, true),
            plain(&n.module, ColumnType::Text, true),
            plain(&n.model, ColumnType::Bigint, true),
            plain(&n.key, ColumnType::Text, true),
            plain(&n.kind, ColumnType::Text, true),
            plain(&n.record, ColumnType::Bigint, true),
            plain(&n.shipped, ColumnType::Jsonb, true),
            plain(&n.retired_at, ColumnType::Timestamptz, false),
            TableColumn::Plain(Column {
                name: n.loaded_at.clone(),
                ty: ColumnType::Timestamptz,
                not_null: true,
                default: Some(DefaultExpr::Now),
            }),
        ],
        primary_key: PrimaryKey {
            name: object(t, "key", "pk")?,
            columns: vec![
                n.tenant.clone(),
                n.module.clone(),
                n.model.clone(),
                n.key.clone(),
            ],
        },
        checks: vec![],
        app_role: app_role.clone(),
    }))
}

/// `zn_tenant_hold`.
pub const HOLD_TABLE: &str = "zn_tenant_hold";

/// The names of `zn_tenant_hold`, validated once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HoldNames {
    pub table: Ident,
    pub id: Ident,
    pub tenant: Ident,
    pub code: Ident,
    pub message: Ident,
    pub held_at: Ident,
    /// Set when an operator released the hold (`zn tenant release`); cleared when a run holds the
    /// tenant again.
    pub released_at: Ident,
    /// The alias of every statement on the table.
    pub h: Ident,
}

impl HoldNames {
    pub(crate) fn new() -> Result<Self, IdentError> {
        Ok(Self {
            table: Ident::new(HOLD_TABLE)?,
            id: Ident::new("id")?,
            tenant: Ident::new(TENANT_COLUMN)?,
            code: Ident::new("code")?,
            message: Ident::new("message")?,
            held_at: Ident::new("held_at")?,
            released_at: Ident::new("released_at")?,
            h: Ident::new("h")?,
        })
    }
}

/// `zn_tenant_hold` (tenant-scoped, `docs/decisions.md` 5 "Shipped data"): at most one row per
/// tenant, keyed `(tenant_id)`, present while the tenant is held because its data could not move:
/// `code` the install error's code (`ZN-M089`, `ZN-M090`, `ZN-M130`, `ZN-M160`), `message` its text, `held_at` when the
/// last failing run recorded it. A run that moves the tenant to the target deletes the row.
fn hold_table(app_role: &AppRole) -> Result<DdlOp, IdentError> {
    let n = HoldNames::new()?;
    let t = &n.table;
    let ids = Names::new()?;
    Ok(DdlOp::CreateTable(CreateTable {
        table: t.clone(),
        columns: vec![
            identity(t, &ids)?,
            plain(&n.tenant, ColumnType::Bigint, true),
            plain(&n.code, ColumnType::Text, true),
            plain(&n.message, ColumnType::Text, true),
            TableColumn::Plain(Column {
                name: n.held_at.clone(),
                ty: ColumnType::Timestamptz,
                not_null: true,
                default: Some(DefaultExpr::Now),
            }),
        ],
        primary_key: PrimaryKey {
            name: object(t, "tenant", "pk")?,
            columns: vec![n.tenant.clone()],
        },
        checks: vec![],
        app_role: app_role.clone(),
    }))
}

// ── operator release of a hold (decisions 5 "Releasing a hold") ──

/// `zn_tenant_hold_release`.
pub const RELEASE_TABLE: &str = "zn_tenant_hold_release";

/// The framework migration that adds the hold release ([`hold_release`]); `zn tenant release`
/// refuses until the ledger has it.
pub const HOLD_RELEASE_MIGRATION: &str = "install-0006-hold-release";

/// The names of `zn_tenant_hold_release`, validated once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReleaseNames {
    pub table: Ident,
    pub id: Ident,
    pub tenant: Ident,
    pub code: Ident,
    pub message: Ident,
    pub held_at: Ident,
    pub reason: Ident,
    pub released_by: Ident,
    /// The database role the release logged in as (`session_user`, the column's default).
    pub released_as: Ident,
    pub released_at: Ident,
}

impl ReleaseNames {
    pub(crate) fn new() -> Result<Self, IdentError> {
        Ok(Self {
            table: Ident::new(RELEASE_TABLE)?,
            id: Ident::new("id")?,
            tenant: Ident::new(TENANT_COLUMN)?,
            code: Ident::new("code")?,
            message: Ident::new("message")?,
            held_at: Ident::new("held_at")?,
            reason: Ident::new("reason")?,
            released_by: Ident::new("released_by")?,
            released_as: Ident::new("released_as")?,
            released_at: Ident::new("released_at")?,
        })
    }
}

/// `install-0006-hold-release` (risk R0: a nullable column without a default is metadata only, and
/// a new table): `zn_tenant_hold.released_at`, then `zn_tenant_hold_release` (tenant-scoped,
/// keyed `(tenant_id, id)`), one row per hold an operator released, append-only for the
/// application role (`UPDATE` and `DELETE` revoked): the hold's `code`, `message` and `held_at`
/// as they were, the operator's `reason`, who released it (`released_by`, the operator's name),
/// the database role it logged in as (`released_as`, `session_user`) and when (`released_at`,
/// the database's `now()`).
fn hold_release(app_role: &AppRole) -> Result<Vec<DdlOp>, IdentError> {
    let hold = HoldNames::new()?;
    let n = ReleaseNames::new()?;
    let t = &n.table;
    let ids = Names::new()?;
    let added = DdlOp::AddColumn {
        table: hold.table.clone(),
        column: Column {
            name: hold.released_at.clone(),
            ty: ColumnType::Timestamptz,
            not_null: false,
            default: None,
        },
    };
    let audit = DdlOp::CreateTable(CreateTable {
        table: t.clone(),
        columns: vec![
            identity(t, &ids)?,
            plain(&n.tenant, ColumnType::Bigint, true),
            plain(&n.code, ColumnType::Text, true),
            plain(&n.message, ColumnType::Text, true),
            plain(&n.held_at, ColumnType::Timestamptz, true),
            plain(&n.reason, ColumnType::Text, true),
            plain(&n.released_by, ColumnType::Text, true),
            TableColumn::Plain(Column {
                name: n.released_as.clone(),
                ty: ColumnType::Text,
                not_null: true,
                default: Some(DefaultExpr::SessionUser),
            }),
            TableColumn::Plain(Column {
                name: n.released_at.clone(),
                ty: ColumnType::Timestamptz,
                not_null: true,
                default: Some(DefaultExpr::Now),
            }),
        ],
        primary_key: PrimaryKey {
            name: object(t, "id", "pk")?,
            columns: vec![n.tenant.clone(), n.id.clone()],
        },
        checks: vec![],
        app_role: app_role.clone(),
    });
    // An audit record: the application role adds and reads rows, never changes or removes one.
    let append_only = DdlOp::AppendOnly {
        table: t.clone(),
        app_role: app_role.clone(),
    };
    Ok(vec![added, audit, append_only])
}

// ── the relaxed columns (docs/decisions.md section 3 "A field made optional during a rolling
// deploy") ──

/// The framework migration that creates `zn_relaxed_column` and `zn_relaxed_mark` (risk R0: two new
/// control tables, nothing existing touched).
pub const RELAXED_MIGRATION: &str = "install-0007-relaxed";

// ── which framework recorded a release (docs/decisions.md 7.17 part 4, #573) ──

/// The framework migration that adds `zn_schema_release.numbered_indexes` (risk R0: a column with a
/// constant default on a control table, metadata only; every release before it reads `false`, as
/// one an older framework recorded).
pub const NUMBERED_MIGRATION: &str = "install-0008-numbered";

// ── the key of the target each release was recorded for (docs/decisions.md 5, #849) ──

/// The framework migration that adds `zn_schema_release.sync_sha256` (risk R0: a nullable column
/// with no default on a control table, metadata only, nothing backfilled; every release before it
/// reads null, whose tenants are judged by time alone).
pub const RELEASE_SYNC_MIGRATION: &str = "install-0009-release-sync";

// ── which framework's ids a release made (docs/decisions.md 5 "Ids generated always", #754) ──

/// The framework migration that adds `zn_schema_release.ids_always` (risk R0: a column with a
/// constant default on a control table, metadata only; every release before it reads `false`, as
/// one whose module ids were made by default).
pub const IDS_MIGRATION: &str = "install-0010-ids";

// ── the steps a release recorded (docs/decisions.md 5 "The install executor", #985) ──

/// The framework migration that adds `zn_schema_release.steps` (risk R0: a nullable column with no
/// default on a control table, metadata only, nothing backfilled; a release before it reads null
/// and is planned again).
pub const STEPS_MIGRATION: &str = "install-0013-steps";

// ── the bridges a release holds (docs/decisions.md 5 "A held bridge", #1083) ──

/// The framework migration that adds `zn_schema_release.held` and `.loose` (risk R0: two nullable
/// columns with no default on a control table, metadata only, nothing backfilled; a release before
/// it reads null, as one of a framework that did not know of held bridges).
pub const HELD_MIGRATION: &str = "install-0016-held";

/// The framework migration that creates `zn_schema_release`: before it nothing is installed.
pub const RELEASE_MIGRATION: &str = "install-0001-release";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tenant_tables_force_isolation_and_grant_the_app_role() {
        let role = Ident::new("zn_app").ok().and_then(|i| AppRole::new(i).ok());
        let Some(role) = role else {
            panic!("role");
        };
        let lists = framework_migrations(&role).unwrap_or_else(|e| panic!("{e}"));
        let ids: Vec<&str> = lists.iter().map(|m| m.id).collect();
        assert_eq!(
            ids,
            [
                "install-0001-release",
                "install-0002-module",
                "install-0003-data",
                "install-0004-hold",
                "install-0005-sync",
                "install-0006-hold-release",
                "install-0007-relaxed",
                "files-0001-tables",
                "install-0008-numbered",
                "sql-0011-cascade",
                "install-0009-release-sync",
                "install-0010-ids",
                "install-0013-steps",
                "install-0016-held"
            ]
        );
        let relaxed: Vec<String> = lists[6].ops.iter().flat_map(DdlOp::statements).collect();
        let relaxed = relaxed.join("\n");
        assert!(relaxed.contains("\"zn_relaxed_column\""), "{relaxed}");
        assert!(relaxed.contains("\"zn_relaxed_mark\""), "{relaxed}");
        assert!(!relaxed.contains("zn_app"), "owner only: {relaxed}");
        assert_eq!(
            lists[5].ops.first().map(DdlOp::statements),
            Some(vec![
                "ALTER TABLE \"zn_tenant_hold\" ADD COLUMN \"released_at\" timestamptz".to_owned()
            ]),
            "nullable, no default: metadata only"
        );
        let release: Vec<String> = lists[5].ops.iter().flat_map(DdlOp::statements).collect();
        let release = release.join("\n");
        assert!(
            release.contains(
                "CONSTRAINT \"zn_tenant_hold_release__id__pk\" PRIMARY KEY (\"tenant_id\", \"id\")"
            ),
            "{release}"
        );
        assert!(release.contains("FORCE ROW LEVEL SECURITY"), "{release}");
        assert!(
            release.contains("\"released_as\" text NOT NULL DEFAULT session_user"),
            "{release}"
        );
        assert!(release.contains("TO \"zn_app\""), "{release}");
        assert!(
            release
                .ends_with("REVOKE UPDATE, DELETE ON \"zn_tenant_hold_release\" FROM \"zn_app\""),
            "append-only: {release}"
        );
        let sync: Vec<String> = lists[4].ops.iter().flat_map(DdlOp::statements).collect();
        let sync = sync.join("\n");
        assert!(sync.contains("PRIMARY KEY (\"tenant_id\")"), "{sync}");
        assert!(
            !sync.contains("zn_app") && !sync.contains("ROW LEVEL SECURITY"),
            "owner only: {sync}"
        );
        let hold: Vec<String> = lists[3].ops.iter().flat_map(DdlOp::statements).collect();
        let hold = hold.join("\n");
        assert!(
            hold.contains("CONSTRAINT \"zn_tenant_hold__tenant__pk\" PRIMARY KEY (\"tenant_id\")"),
            "{hold}"
        );
        assert!(hold.contains("FORCE ROW LEVEL SECURITY"), "{hold}");
        let data: Vec<String> = lists[2].ops.iter().flat_map(DdlOp::statements).collect();
        let data = data.join("\n");
        assert!(
            data.contains(
                "CONSTRAINT \"zn_module_data__key__pk\" PRIMARY KEY (\"tenant_id\", \"module\", \"model\", \"key\")"
            ),
            "{data}"
        );
        assert!(data.contains("FORCE ROW LEVEL SECURITY"), "{data}");
        assert!(data.contains("TO \"zn_app\""), "{data}");
        let sql: Vec<String> = lists[1].ops.iter().flat_map(DdlOp::statements).collect();
        let all = sql.join("\n");
        assert!(
            all.contains(
                "CONSTRAINT \"zn_module__module__pk\" PRIMARY KEY (\"tenant_id\", \"module\")"
            ),
            "{all}"
        );
        assert!(
            all.contains("PRIMARY KEY (\"tenant_id\", \"module\", \"step\")"),
            "{all}"
        );
        assert_eq!(all.matches("FORCE ROW LEVEL SECURITY").count(), 2, "{all}");
        assert!(all.contains("TO \"zn_app\""), "{all}");
        // One transaction each, but the filestore's (below).
        assert!(
            lists[..7]
                .iter()
                .flat_map(|m| &m.ops)
                .all(DdlOp::in_transaction)
        );
    }

    #[test]
    fn the_filestore_tables_come_before_any_plan_and_build_their_indexes_op_by_op() {
        let role = Ident::new("zn_app").ok().and_then(|i| AppRole::new(i).ok());
        let Some(role) = role else {
            panic!("role");
        };
        let lists = framework_migrations(&role).map_err(|e| e.to_string());
        let Ok(lists) = lists else {
            panic!("{lists:?}");
        };
        let Some(files) = lists.iter().find(|m| m.id == zn_sql::files::MIGRATION) else {
            panic!("no filestore migration");
        };
        let sql: Vec<String> = files.ops.iter().flat_map(DdlOp::statements).collect();
        assert!(
            sql.iter()
                .any(|s| s.starts_with("CREATE TABLE \"zn_file\"")),
            "{sql:?}"
        );
        // Its indexes are built concurrently, op by op like the queue's, each skipped when present,
        // so a stopped run resumes.
        assert!(!files.ops.iter().all(DdlOp::in_transaction));
    }

    /// The release's key (#849): a nullable column with no default, so nothing is rewritten or
    /// backfilled (its place in the list: the test above).
    #[test]
    fn the_release_key_is_a_nullable_column() {
        let role = Ident::new("zn_app").ok().and_then(|i| AppRole::new(i).ok());
        let Some(lists) = role.and_then(|r| framework_migrations(&r).ok()) else {
            panic!("the lists build");
        };
        let Some(last) = lists.iter().find(|m| m.id == RELEASE_SYNC_MIGRATION) else {
            panic!("no release key");
        };
        assert_eq!(
            last.ops
                .iter()
                .flat_map(DdlOp::statements)
                .collect::<Vec<_>>(),
            ["ALTER TABLE \"zn_schema_release\" ADD COLUMN \"sync_sha256\" text"]
        );
    }

    // ── which framework's ids a release made (#754) ──

    #[test]
    fn the_ids_column_is_added_with_a_constant_default() {
        let role = Ident::new("zn_app").ok().and_then(|i| AppRole::new(i).ok());
        let Some(role) = role else {
            panic!("role");
        };
        let lists = framework_migrations(&role).unwrap_or_else(|e| panic!("{e}"));
        let ids = lists
            .iter()
            .find(|m| m.id == IDS_MIGRATION)
            .map(|m| (m.id, m.ops.iter().flat_map(DdlOp::statements).collect()));
        assert_eq!(
            ids,
            Some((
                IDS_MIGRATION,
                vec![
                    "ALTER TABLE \"zn_schema_release\" ADD COLUMN \"ids_always\" boolean NOT NULL \
                     DEFAULT false"
                        .to_owned()
                ]
            )),
            "metadata only: every release before it reads false"
        );
    }

    // ── the steps a release recorded (#985) ──

    #[test]
    fn the_steps_column_is_nullable() {
        let role = Ident::new("zn_app").ok().and_then(|i| AppRole::new(i).ok());
        let Some(role) = role else {
            panic!("role");
        };
        let lists = framework_migrations(&role).unwrap_or_else(|e| panic!("{e}"));
        let steps = lists
            .iter()
            .find(|m| m.id == STEPS_MIGRATION)
            .map(|m| (m.id, m.ops.iter().flat_map(DdlOp::statements).collect()));
        assert_eq!(
            steps,
            Some((
                STEPS_MIGRATION,
                vec!["ALTER TABLE \"zn_schema_release\" ADD COLUMN \"steps\" jsonb".to_owned()]
            )),
            "metadata only: every release before it reads null"
        );
    }

    // ── the bridges a release holds (#1083) ──

    #[test]
    fn the_held_and_loose_columns_are_nullable() {
        let role = Ident::new("zn_app").ok().and_then(|i| AppRole::new(i).ok());
        let Some(role) = role else {
            panic!("role");
        };
        let lists = framework_migrations(&role).unwrap_or_else(|e| panic!("{e}"));
        let held: Vec<String> = lists
            .iter()
            .filter(|m| m.id == HELD_MIGRATION)
            .flat_map(|m| m.ops.iter().flat_map(DdlOp::statements))
            .collect();
        assert_eq!(
            held,
            [
                "ALTER TABLE \"zn_schema_release\" ADD COLUMN \"held\" jsonb",
                "ALTER TABLE \"zn_schema_release\" ADD COLUMN \"loose\" jsonb",
            ],
            "metadata only: every release before them reads null"
        );
    }
}
