//! The tenant-scoped tables of this crate and their framework migrations (docs/decisions.md 7.1).
//!
//! - `zn_credential`: one row per user who can sign in with a password. Keyed `(tenant_id, login)`,
//!   unique `(tenant_id, user)`. `auth_epoch` starts at the creation time in microseconds and ends
//!   every session of the user when bumped; `failed_count`, `failed_since` and `locked_until` are the
//!   per-login backstop (failures per hour across all addresses, then exponential backoff).
//! - `zn_session`: one row per signed-in browser, keyed `(tenant_id, token_sha256)`; the token itself
//!   is never stored. A session is valid only while its `auth_epoch` equals its credential's. Its
//!   `(tenant_id, user)` references the credential `ON DELETE CASCADE`, so a deleted credential takes
//!   its sessions along and a re-created one never revives them.
//! - `zn_login_failure`: failed sign-ins per `(tenant_id, user, prefix)`, the prefix being the
//!   client's /32 (IPv4) or /64 (IPv6) network. It drives the lock that keeps an attacker's network
//!   out without locking the user out from elsewhere; it also cascades from the credential.
//! - `auth-0004-session-breached` adds `zn_session.breached` (`boolean NOT NULL DEFAULT false`, a
//!   constant default, so no rewrite): sign-in marks a session whose password is in the breached
//!   list (docs/decisions.md 7.9 "At sign-in too").
//! - `auth-0008-credential-setup` adds `zn_credential.setup` (`boolean NOT NULL DEFAULT false`, a
//!   constant default, so no rewrite): `true` while the password is the random one `zn tenant
//!   create` or `zn tenant token --reset-password` set, which nobody knows; only then may a user set
//!   their own password through the record route (docs/decisions.md 7.9). `auth-0004` to `auth-0007`
//!   are named by the 7.9 design.
//!
//! Every table gets an `id` identity column, because the query model keys updates and deletes on
//! `id`; every such statement also filters on the table's key, so it uses the primary key index.
//! Names follow `zn_engine::physical` (`<table>__<subject>__<kind>`). The foreign key from `user` to
//! `base:user` arrives with module `base`.

use zn_sql::Ident;
use zn_sql::IdentError;
use zn_sql::ddl::{
    AppRole, Check, Column, ColumnType, CreateTable, DdlOp, DefaultExpr, ForeignKey,
    FrameworkMigration, Generated, Identity, Index, Literal, NamedCheck, OnDelete, PrimaryKey,
    TENANT_COLUMN, TableColumn,
};

/// Most code points of a login name.
pub const LOGIN_MAX_CHARS: usize = 254;
/// Most bytes of a stored PHC string; ours are about 100.
const HASH_MAX_CHARS: u32 = 512;
/// Most characters of a stored client prefix (`ffff:ffff:ffff:ffff::/64` has 24).
const PREFIX_MAX_CHARS: u32 = 64;

/// Every name this crate puts into SQL, validated once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Names {
    pub credential: Ident,
    pub session: Ident,
    pub login_failure: Ident,
    pub id: Ident,
    pub tenant: Ident,
    pub user: Ident,
    pub login: Ident,
    pub password_hash: Ident,
    pub auth_epoch: Ident,
    pub failed_count: Ident,
    pub failed_since: Ident,
    pub locked_until: Ident,
    pub updated_at: Ident,
    pub token_sha256: Ident,
    pub created_at: Ident,
    pub last_seen: Ident,
    pub expires_at: Ident,
    pub prefix: Ident,
    pub window_start: Ident,
    pub breached: Ident,
    pub setup: Ident,
    /// Aliases: `c` for credentials, `s` for sessions, `f` for login failures, `u` for the user's
    /// record (the principal model's table).
    pub c: Ident,
    pub s: Ident,
    pub f: Ident,
    pub u: Ident,
}

impl Names {
    pub(crate) fn new() -> Result<Self, IdentError> {
        Ok(Self {
            credential: Ident::new("zn_credential")?,
            session: Ident::new("zn_session")?,
            login_failure: Ident::new("zn_login_failure")?,
            id: Ident::new("id")?,
            tenant: Ident::new(TENANT_COLUMN)?,
            user: Ident::new("user")?,
            login: Ident::new("login")?,
            password_hash: Ident::new("password_hash")?,
            auth_epoch: Ident::new("auth_epoch")?,
            failed_count: Ident::new("failed_count")?,
            failed_since: Ident::new("failed_since")?,
            locked_until: Ident::new("locked_until")?,
            updated_at: Ident::new("updated_at")?,
            token_sha256: Ident::new("token_sha256")?,
            created_at: Ident::new("created_at")?,
            last_seen: Ident::new("last_seen")?,
            expires_at: Ident::new("expires_at")?,
            prefix: Ident::new("prefix")?,
            window_start: Ident::new("window_start")?,
            breached: Ident::new("breached")?,
            setup: Ident::new("setup")?,
            c: Ident::new("c")?,
            s: Ident::new("s")?,
            f: Ident::new("f")?,
            u: Ident::new("u")?,
        })
    }
}

/// `<table>__<subject>__<kind>`, as `zn_engine::physical::object_name` names it.
fn object(table: &Ident, subject: &str, kind: &str) -> Result<Ident, IdentError> {
    Ident::new(&format!("{}__{subject}__{kind}", table.as_str()))
}

fn plain(
    name: &Ident,
    ty: ColumnType,
    not_null: bool,
    default: Option<DefaultExpr>,
) -> TableColumn {
    TableColumn::Plain(Column {
        name: name.clone(),
        ty,
        not_null,
        default,
    })
}

fn identity(table: &Ident, n: &Names) -> Result<TableColumn, IdentError> {
    Ok(TableColumn::Identity(Identity {
        column: n.id.clone(),
        sequence: object(table, "id", "seq")?,
        start: 1,
        generated: Generated::Always,
    }))
}

fn zero() -> DefaultExpr {
    DefaultExpr::Value(Literal::Int(0))
}

fn max_chars(table: &Ident, column: &Ident, max: u32) -> Result<NamedCheck, IdentError> {
    Ok(NamedCheck {
        name: object(table, column.as_str(), "ck")?,
        check: Check::MaxChars {
            column: column.clone(),
            max,
        },
    })
}

fn credential(n: &Names, app_role: &AppRole) -> Result<FrameworkMigration, IdentError> {
    let t = &n.credential;
    let table = CreateTable {
        table: t.clone(),
        columns: vec![
            identity(t, n)?,
            plain(&n.tenant, ColumnType::Bigint, true, None),
            plain(&n.user, ColumnType::Bigint, true, None),
            plain(&n.login, ColumnType::Text, true, None),
            plain(&n.password_hash, ColumnType::Text, true, None),
            // Written explicitly (creation time in microseconds); no default.
            plain(&n.auth_epoch, ColumnType::Bigint, true, None),
            plain(&n.failed_count, ColumnType::Bigint, true, Some(zero())),
            plain(&n.failed_since, ColumnType::Timestamptz, false, None),
            plain(&n.locked_until, ColumnType::Timestamptz, false, None),
            plain(
                &n.updated_at,
                ColumnType::Timestamptz,
                true,
                Some(DefaultExpr::Now),
            ),
        ],
        primary_key: PrimaryKey {
            name: object(t, "login", "pk")?,
            columns: vec![n.tenant.clone(), n.login.clone()],
        },
        checks: vec![
            max_chars(
                t,
                &n.login,
                u32::try_from(LOGIN_MAX_CHARS).unwrap_or(u32::MAX),
            )?,
            max_chars(t, &n.password_hash, HASH_MAX_CHARS)?,
        ],
        app_role: app_role.clone(),
    };
    let one_per_user = Index {
        name: object(t, "user", "uq")?,
        table: t.clone(),
        columns: vec![n.tenant.clone(), n.user.clone()],
        unique: true,
        desc_nulls_last: Vec::new(),
    };
    Ok(FrameworkMigration {
        id: "auth-0001-credential",
        ops: vec![DdlOp::CreateTable(table), DdlOp::CreateIndex(one_per_user)],
    })
}

/// `create`, then (when `index`) an index on `(tenant_id, user)`, then the composite foreign key to
/// the credential `ON DELETE CASCADE`, added `NOT VALID` and validated (the table is empty).
fn with_user_reference(
    create: DdlOp,
    t: &Ident,
    n: &Names,
    index: bool,
) -> Result<Vec<DdlOp>, IdentError> {
    let columns = vec![n.tenant.clone(), n.user.clone()];
    let fk = object(t, "user", "fk")?;
    let mut ops = vec![create];
    if index {
        ops.push(DdlOp::CreateIndex(Index {
            name: object(t, "user", "ix")?,
            table: t.clone(),
            columns: columns.clone(),
            unique: false,
            desc_nulls_last: Vec::new(),
        }));
    }
    ops.push(DdlOp::AddForeignKey(ForeignKey {
        table: t.clone(),
        name: fk.clone(),
        columns: columns.clone(),
        ref_table: n.credential.clone(),
        ref_columns: columns,
        on_delete: OnDelete::Cascade,
        replace: false,
    }));
    ops.push(DdlOp::ValidateConstraint {
        table: t.clone(),
        name: fk,
    });
    Ok(ops)
}

fn session(n: &Names, app_role: &AppRole) -> Result<FrameworkMigration, IdentError> {
    let t = &n.session;
    let table = CreateTable {
        table: t.clone(),
        columns: vec![
            identity(t, n)?,
            plain(&n.tenant, ColumnType::Bigint, true, None),
            plain(&n.token_sha256, ColumnType::Text, true, None),
            plain(&n.user, ColumnType::Bigint, true, None),
            plain(
                &n.created_at,
                ColumnType::Timestamptz,
                true,
                Some(DefaultExpr::Now),
            ),
            plain(&n.last_seen, ColumnType::Timestamptz, true, None),
            plain(&n.expires_at, ColumnType::Timestamptz, true, None),
            plain(&n.auth_epoch, ColumnType::Bigint, true, None),
        ],
        primary_key: PrimaryKey {
            name: object(t, "token_sha256", "pk")?,
            columns: vec![n.tenant.clone(), n.token_sha256.clone()],
        },
        checks: vec![max_chars(t, &n.token_sha256, 64)?],
        app_role: app_role.clone(),
    };
    Ok(FrameworkMigration {
        id: "auth-0002-session",
        ops: with_user_reference(DdlOp::CreateTable(table), t, n, true)?,
    })
}

fn login_failure(n: &Names, app_role: &AppRole) -> Result<FrameworkMigration, IdentError> {
    let t = &n.login_failure;
    let table = CreateTable {
        table: t.clone(),
        columns: vec![
            identity(t, n)?,
            plain(&n.tenant, ColumnType::Bigint, true, None),
            plain(&n.user, ColumnType::Bigint, true, None),
            plain(&n.prefix, ColumnType::Text, true, None),
            plain(&n.failed_count, ColumnType::Bigint, true, Some(zero())),
            plain(&n.window_start, ColumnType::Timestamptz, true, None),
            plain(&n.locked_until, ColumnType::Timestamptz, false, None),
        ],
        // Leads with (tenant_id, user), so it also serves the foreign key.
        primary_key: PrimaryKey {
            name: object(t, "prefix", "pk")?,
            columns: vec![n.tenant.clone(), n.user.clone(), n.prefix.clone()],
        },
        checks: vec![max_chars(t, &n.prefix, PREFIX_MAX_CHARS)?],
        app_role: app_role.clone(),
    };
    Ok(FrameworkMigration {
        id: "auth-0003-login-failure",
        ops: with_user_reference(DdlOp::CreateTable(table), t, n, false)?,
    })
}

/// The migrations that create this crate's tables, in order, granting DML to `app_role`. The
/// server's framework-migration runner applies each id once.
///
/// # Errors
/// Never in practice: every name is a constant that the tests prove valid.
pub fn framework_migrations(app_role: &AppRole) -> Result<Vec<FrameworkMigration>, IdentError> {
    let n = Names::new()?;
    Ok(vec![
        credential(&n, app_role)?,
        session(&n, app_role)?,
        login_failure(&n, app_role)?,
        session_breached(&n),
        credential_setup(&n),
    ])
}

/// The sign-in mark of a session whose password is in the breached list: an expand step (risk R0,
/// a column with a constant default, metadata only).
fn session_breached(n: &Names) -> FrameworkMigration {
    FrameworkMigration {
        id: "auth-0004-session-breached",
        ops: vec![DdlOp::AddColumn {
            table: n.session.clone(),
            column: Column {
                name: n.breached.clone(),
                ty: ColumnType::Boolean,
                not_null: true,
                default: Some(DefaultExpr::Value(Literal::Bool(false))),
            },
        }],
    }
}

// ── the setup password | hardening ──

/// The mark of a credential whose password is the random one the operator's setup set: an expand
/// step (risk R0, a column with a constant default, metadata only).
fn credential_setup(n: &Names) -> FrameworkMigration {
    FrameworkMigration {
        id: "auth-0008-credential-setup",
        ops: vec![DdlOp::AddColumn {
            table: n.credential.clone(),
            column: Column {
                name: n.setup.clone(),
                ty: ColumnType::Boolean,
                not_null: true,
                default: Some(DefaultExpr::Value(Literal::Bool(false))),
            },
        }],
    }
}

#[cfg(test)]
mod tests;
