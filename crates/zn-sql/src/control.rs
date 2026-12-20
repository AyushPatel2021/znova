//! The control connection: tenants, their hosts and the framework migration ledger
//! (`docs/decisions.md` section 7.1).
//!
//! Control tables describe tenants instead of belonging to one, so they have no row-level security and
//! the application role cannot read them. The server reaches them through a separate connection as the
//! owner (or a control role), with the fixed, parameterised statements of this module only:
//!
//! - [`Control`] serves requests: the tenant of a host, and creating tenants and hosts.
//! - [`Migrator`] runs framework migrations at startup: an advisory lock, the `zn_migration` ledger,
//!   and applying [`FrameworkMigration`](crate::ddl::FrameworkMigration) entries built from typed
//!   [`DdlOp`]s (in [`migrator`]).
//!
//! The server owns the migration list that creates `zn_tenant` and `zn_tenant_host`; its ops come
//! from [`tenant_tables`], next to the statements that read and write them.

use std::sync::{Arc, Mutex};

use crate::db::Owned;

use crate::db::{Bounded, Limits, execute, lock, parse_config, run};
use crate::ddl::{
    self, ColumnType, CreateControlTable, DdlOp, DefaultExpr, PrimaryKey, TableColumn,
};
use crate::error::DbError;
use crate::ident::Ident;
use crate::query::{Statement, TenantId, Value};

pub mod lock_wait;
pub mod migrator;

pub use lock_wait::{ConcurrentLock, LockWait};

pub use migrator::{
    ApplyFailure, DEV, FLAG_TABLE, MIGRATION_LOCK, Migrator, RELEASE_TABLE, Release, ReleasePhase,
    SERVER_APPLICATION, SYNC_PAGE, SYNC_TABLE, ledger, release_tables, sync_table,
};

/// `zn_tenant (id, name, status, created_at)`.
pub const TENANT_TABLE: &str = "zn_tenant";
/// `zn_tenant_host (host primary key, tenant_id, created_at)`.
pub const HOST_TABLE: &str = "zn_tenant_host";
/// `zn_migration (id primary key, applied_at)`: one row per applied framework migration.
pub const LEDGER_TABLE: &str = "zn_migration";
/// The status of a tenant whose hosts resolve; any other status reads as an unknown host.
pub const ACTIVE: &str = "active";

/// Longest host name (RFC 1035 limit).
const MAX_HOST: usize = 253;

const HOST_LOOKUP: &str = "SELECT h.\"tenant_id\" FROM \"zn_tenant_host\" AS h \
     JOIN \"zn_tenant\" AS t ON t.\"id\" = h.\"tenant_id\" \
     WHERE h.\"host\" = $1::text AND t.\"status\" = 'active'";
const CREATE_TENANT: &str =
    "INSERT INTO \"zn_tenant\" (\"name\") VALUES ($1::text) RETURNING \"id\"";
const ADD_HOST: &str =
    "INSERT INTO \"zn_tenant_host\" (\"host\", \"tenant_id\") VALUES ($1::text, $2::int8)";
const PING: &str = "SELECT true";
const TENANT_IDS: &str = "SELECT \"id\" FROM \"zn_tenant\" ORDER BY \"id\"";
const TENANT_ACTIVITY: &str =
    "SELECT \"id\", \"status\" = 'active' FROM \"zn_tenant\" ORDER BY \"id\"";
/// Reads no row, but needs the privilege to read the host table.
const HOSTS_READABLE: &str = "SELECT 1 FROM \"zn_tenant_host\" LIMIT 0";
/// Whether role `$1`, or any role it is a member of in any way, holds any privilege on one of the
/// control relations named in `$2` (a JSON array: [`CONTROL_RELATIONS`], the tables and their id
/// sequences), directly or by a column grant (a superuser holds them all). Membership is read with
/// `MEMBER`, not `SET`: a membership `WITH ADMIN TRUE, INHERIT FALSE, SET FALSE` may grant itself
/// `SET TRUE` and then `SET ROLE` to the group (measured review 2026-12-20). `MAINTAIN` (also
/// through `pg_maintain`) counts: it may `LOCK` a control table in `ACCESS EXCLUSIVE` mode, which
/// stops every host lookup for every tenant (measured review 2026-12-20).
const ROLE_REACHES_CONTROL: &str = "SELECT EXISTS (SELECT 1 FROM pg_roles AS r, pg_class AS c \
     WHERE (r.rolname = $1::text OR pg_has_role($1::text, r.oid, 'MEMBER')) \
     AND c.oid IN (SELECT to_regclass(quote_ident(n)) FROM jsonb_array_elements_text($2::jsonb) AS n) \
     AND CASE WHEN c.relkind = 'S' \
     THEN has_sequence_privilege(r.oid, c.oid, 'USAGE, SELECT, UPDATE') \
     ELSE has_table_privilege(r.oid, c.oid, 'SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER, MAINTAIN') \
     OR has_any_column_privilege(r.oid, c.oid, 'SELECT, INSERT, UPDATE, REFERENCES') END)";
/// A tenant and its first host in one statement, so neither exists without the other.
const CREATE_TENANT_WITH_HOST: &str = "WITH t AS (INSERT INTO \"zn_tenant\" (\"name\") \
     VALUES ($1::text) RETURNING \"id\"), h AS (INSERT INTO \"zn_tenant_host\" (\"host\", \"tenant_id\") \
     SELECT $2::text, t.\"id\" FROM t) SELECT \"id\" FROM t";
/// One keyset page of the hosts of active tenants, by host (the primary key's order and index).
const ACTIVE_HOSTS_PAGE: &str = "SELECT h.\"host\", h.\"tenant_id\" FROM \"zn_tenant_host\" AS h \
     JOIN \"zn_tenant\" AS t ON t.\"id\" = h.\"tenant_id\" \
     WHERE h.\"host\" > $1::text AND t.\"status\" = 'active' ORDER BY h.\"host\" LIMIT $2::int8";

fn stmt(sql: &str, params: Vec<Value>) -> Statement {
    Statement {
        sql: sql.to_owned(),
        params: params.into_iter().map(Some).collect(),
    }
}

/// A host as stored and looked up: ASCII lowercase, without a trailing dot; `None` when it is empty,
/// longer than 253 bytes or holds anything but letters, digits, `-`, `.` and `:` (IPv6 literals).
#[must_use]
pub fn normal_host(host: &str) -> Option<String> {
    let host = host.strip_suffix('.').unwrap_or(host);
    let valid = !host.is_empty()
        && host.len() <= MAX_HOST
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b':'));
    valid.then(|| host.to_ascii_lowercase())
}

/// The connection that resolves hosts and manages tenants. Cheap to clone; a closed connection is
/// reopened, and a lookup retried once.
#[derive(Clone)]
pub struct Control {
    inner: Arc<Inner>,
}

struct Inner {
    config: Bounded,
    client: Mutex<Arc<Owned>>,
}

impl Control {
    /// [`Control::connect_with`] the control connection's own bounds ([`Limits::CONTROL`]).
    ///
    /// # Errors
    /// As [`Control::connect_with`].
    pub async fn connect(url: &str) -> Result<Self, DbError> {
        Self::connect_with(url, Limits::CONTROL).await
    }

    /// The live client, reopened when the server closed it.
    async fn client(&self) -> Result<Arc<Owned>, DbError> {
        let current = lock(&self.inner.client).clone();
        if !current.is_closed() {
            return Ok(current);
        }
        let fresh = Arc::new(self.inner.config.open().await?);
        *lock(&self.inner.client) = fresh.clone();
        Ok(fresh)
    }

    /// Runs an idempotent read, retried once on a fresh connection when the first one was lost.
    async fn read(&self, st: &Statement) -> Result<Vec<Vec<Option<Value>>>, DbError> {
        let client = self.client().await?;
        let first = run(&client, st).await;
        if first.is_err() && client.is_closed() {
            let fresh = self.client().await?;
            return run(&fresh, st).await;
        }
        first
    }

    /// The active tenant `host` belongs to; `None` for an unknown or malformed host, or a tenant that
    /// is not active.
    ///
    /// # Errors
    /// `ZN-S320` connection lost twice, `ZN-S321`.
    pub async fn tenant_for_host(&self, host: &str) -> Result<Option<TenantId>, DbError> {
        let Some(host) = normal_host(host) else {
            return Ok(None);
        };
        let rows = self
            .read(&stmt(HOST_LOOKUP, vec![Value::Text(host)]))
            .await?;
        Ok(match rows.first().and_then(|r| r.first()) {
            Some(Some(Value::Int(id))) => Some(TenantId(*id)),
            _ => None,
        })
    }

    /// Creates an active tenant.
    ///
    /// # Errors
    /// `ZN-S320`, `ZN-S321`; `ZN-S322` when no id comes back.
    pub async fn create_tenant(&self, name: &str) -> Result<TenantId, DbError> {
        let client = self.client().await?;
        let rows = run(
            &client,
            &stmt(CREATE_TENANT, vec![Value::Text(name.to_owned())]),
        )
        .await?;
        match rows.first().and_then(|r| r.first()) {
            Some(Some(Value::Int(id))) => Ok(TenantId(*id)),
            _ => Err(DbError::Decode(
                "creating a tenant returned no id".to_owned(),
            )),
        }
    }

    /// Points `host` at `tenant`.
    ///
    /// # Errors
    /// `ZN-S321` with SQLSTATE `22023` for a malformed host, `23505` when the host is taken, `23503`
    /// when the tenant does not exist.
    pub async fn add_host(&self, host: &str, tenant: TenantId) -> Result<(), DbError> {
        let Some(host) = normal_host(host) else {
            return Err(DbError::Query {
                sqlstate: Some("22023".to_owned()),
                constraint: None,
                message: "a host is letters, digits, '-', '.' and ':' only, at most 253 bytes"
                    .to_owned(),
            });
        };
        let client = self.client().await?;
        execute(
            &client,
            &stmt(ADD_HOST, vec![Value::Text(host), Value::Int(tenant.0)]),
        )
        .await
        .map(drop)
    }

    /// Whether `role` can reach any control table ([`CONTROL_RELATIONS`], tied to the migrations
    /// that create them: `zn_tenant`, `zn_tenant_host`, `zn_migration`, `zn_schema_release`,
    /// `zn_flag`, `zn_tenant_sync`, `zn_tenant_change`, `zn_secret_check`; a role that could set
    /// `dev` could get a dev build applied, one that could write `zn_tenant_sync` could mark a
    /// tenant up to date and skip its upgrades, one that could read `zn_tenant_change` would list
    /// hosts) or their id sequences in any way: itself, through a column grant, or through a role
    /// it is a member of in any way, an `ADMIN`-only membership included (it may grant itself
    /// `SET` on it). The server refuses to start when the application role can: it would let
    /// a request list other tenants.
    ///
    /// # Errors
    /// `ZN-S320`, `ZN-S321` (SQLSTATE `42704` when the role does not exist).
    pub async fn role_reaches_control_tables(&self, role: &Ident) -> Result<bool, DbError> {
        let rows = self
            .read(&stmt(
                ROLE_REACHES_CONTROL,
                vec![
                    Value::Text(role.as_str().to_owned()),
                    Value::Json(serde_json::json!(CONTROL_RELATIONS)),
                ],
            ))
            .await?;
        Ok(!matches!(
            rows.first().and_then(|r| r.first()),
            Some(Some(Value::Bool(false)))
        ))
    }

    /// Fails unless this connection may read the host table: a zero-row read at startup.
    ///
    /// # Errors
    /// `ZN-S321` (SQLSTATE `42501` without the privilege, `42P01` before the tables exist).
    pub async fn check_hosts_readable(&self) -> Result<(), DbError> {
        self.read(&stmt(HOSTS_READABLE, vec![])).await.map(drop)
    }

    /// One round trip, for readiness checks.
    ///
    /// # Errors
    /// `ZN-S320`, `ZN-S321`.
    pub async fn ping(&self) -> Result<(), DbError> {
        self.read(&stmt(PING, vec![])).await.map(drop)
    }

    /// Every tenant, active or not, by id: the install executor moves each one's data to the
    /// installed release.
    ///
    /// # Errors
    /// `ZN-S320` connection lost twice, `ZN-S321`.
    pub async fn tenant_ids(&self) -> Result<Vec<TenantId>, DbError> {
        let rows = self.read(&stmt(TENANT_IDS, vec![])).await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| match r.first() {
                Some(Some(Value::Int(id))) => Some(TenantId(*id)),
                _ => None,
            })
            .collect())
    }

    /// Creates an active tenant with `host` pointing at it, atomically: when the host is taken or
    /// malformed, no tenant is created either.
    ///
    /// # Errors
    /// `ZN-S321` with SQLSTATE `22023` for a malformed host, `23505` when the host is taken;
    /// `ZN-S320`; `ZN-S322` when no id comes back.
    pub async fn create_tenant_with_host(
        &self,
        name: &str,
        host: &str,
    ) -> Result<TenantId, DbError> {
        let Some(host) = normal_host(host) else {
            return Err(DbError::Query {
                sqlstate: Some("22023".to_owned()),
                constraint: None,
                message: "a host is letters, digits, '-', '.' and ':' only, at most 253 bytes"
                    .to_owned(),
            });
        };
        let client = self.client().await?;
        let rows = run(
            &client,
            &stmt(
                CREATE_TENANT_WITH_HOST,
                vec![Value::Text(name.to_owned()), Value::Text(host)],
            ),
        )
        .await?;
        match rows.first().and_then(|r| r.first()) {
            Some(Some(Value::Int(id))) => Ok(TenantId(*id)),
            _ => Err(DbError::Decode(
                "creating a tenant returned no id".to_owned(),
            )),
        }
    }

    /// Every tenant by id, with whether it is active (any other status is suspended): the job worker
    /// runs framework work for every tenant and module work for active ones only.
    ///
    /// # Errors
    /// As [`Control::tenant_ids`].
    pub async fn tenant_activity(&self) -> Result<Vec<(TenantId, bool)>, DbError> {
        let rows = self.read(&stmt(TENANT_ACTIVITY, vec![])).await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| match r.as_slice() {
                [Some(Value::Int(id)), Some(Value::Bool(active))] => Some((TenantId(*id), *active)),
                _ => None,
            })
            .collect())
    }

    /// Opens the control connection with `limits` as its server-side bounds (startup options, read
    /// back once per connection, also after a reopen).
    ///
    /// # Errors
    /// `ZN-S326` when the limits are invalid or the server does not apply them, `ZN-S320` when the
    /// string is invalid or the server cannot be reached.
    pub async fn connect_with(url: &str, limits: Limits) -> Result<Self, DbError> {
        Self::open_named(url, limits, None).await
    }

    async fn open_named(
        url: &str,
        limits: Limits,
        application: Option<&'static str>,
    ) -> Result<Self, DbError> {
        limits.check("control")?;
        let mut endpoint = parse_config(url)?;
        if let Some(name) = application {
            endpoint.config.application_name(name);
        }
        let config = Bounded::new(&endpoint, limits, "control");
        let client = config.open().await?;
        Ok(Self {
            inner: Arc::new(Inner {
                config,
                client: Mutex::new(Arc::new(client)),
            }),
        })
    }

    /// One page of the hosts of active tenants with their tenant, by host: at most `limit` (at
    /// least one) hosts sorting after `after` (`""` for the first page). The server warms its host
    /// cache with them at start (docs/decisions.md 7.1 "Host lookups").
    ///
    /// # Errors
    /// As [`Control::tenant_ids`].
    pub async fn active_hosts(
        &self,
        after: &str,
        limit: u32,
    ) -> Result<Vec<(String, TenantId)>, DbError> {
        let params = vec![
            Value::Text(after.to_owned()),
            Value::Int(i64::from(limit.max(1))),
        ];
        let rows = self.read(&stmt(ACTIVE_HOSTS_PAGE, params)).await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| match <[_; 2]>::try_from(r) {
                Ok([Some(Value::Text(host)), Some(Value::Int(id))]) => Some((host, TenantId(id))),
                _ => None,
            })
            .collect())
    }

    /// The role the control connection runs as, whether it could escape row-level security (the
    /// same read as [`crate::Db::role`]), and whether it is a member of `app_role` or holds a
    /// privilege on a table under the tenant policy ([`ControlRole`]), so a start refuses an owner,
    /// superuser or tenant-reaching URL. One statement: a catalog read over the tenant policies.
    ///
    /// # Errors
    /// `ZN-S320` connection lost twice, `ZN-S321`; `ZN-S322` when the answer has another shape.
    pub async fn role(&self, app_role: &ddl::AppRole) -> Result<ControlRole, DbError> {
        let rows = self.read(&role::statement(app_role)).await?;
        role::control_role(&rows)
    }
}

/// The ops that create `zn_tenant` and `zn_tenant_host` (with a cascading foreign key to the tenant),
/// granted to `control_role` when one is set. The server's control migration list holds them, so the
/// tables and the statements of [`Control`] are defined side by side.
///
/// # Errors
/// Never in practice: the names are fixed and valid.
pub fn tenant_tables(control_role: Option<&ddl::AppRole>) -> Result<Vec<DdlOp>, crate::IdentError> {
    let id = Ident::new;
    let column = |name: &str, ty, default| -> Result<TableColumn, crate::IdentError> {
        Ok(TableColumn::Plain(ddl::Column {
            name: id(name)?,
            ty,
            not_null: true,
            default,
        }))
    };
    let active = ddl::SqlText::new(ACTIVE).map(|t| DefaultExpr::Value(ddl::Literal::Text(t)));
    let statuses = [ACTIVE, activity::SUSPENDED]
        .into_iter()
        .filter_map(ddl::SqlText::new)
        .collect();
    let tenant = CreateControlTable {
        table: id(TENANT_TABLE)?,
        columns: vec![
            TableColumn::Identity(ddl::Identity {
                column: id("id")?,
                sequence: id("zn_tenant__id__seq")?,
                start: 1,
            }),
            column("name", ColumnType::Text, None)?,
            column("status", ColumnType::Text, active)?,
            column(
                "created_at",
                ColumnType::Timestamptz,
                Some(DefaultExpr::Now),
            )?,
        ],
        primary_key: PrimaryKey {
            name: id("zn_tenant__id__pk")?,
            columns: vec![id("id")?],
        },
        checks: vec![ddl::NamedCheck {
            name: id("zn_tenant__status__ck")?,
            check: ddl::Check::OneOf {
                column: id("status")?,
                values: statuses,
            },
        }],
        control_role: control_role.cloned(),
    };
    let host = CreateControlTable {
        table: id(HOST_TABLE)?,
        columns: vec![
            column("host", ColumnType::Text, None)?,
            column("tenant_id", ColumnType::Bigint, None)?,
            column(
                "created_at",
                ColumnType::Timestamptz,
                Some(DefaultExpr::Now),
            )?,
        ],
        primary_key: PrimaryKey {
            name: id("zn_tenant_host__host__pk")?,
            columns: vec![id("host")?],
        },
        checks: vec![],
        control_role: control_role.cloned(),
    };
    let fk = id("zn_tenant_host__tenant_id__fk")?;
    Ok(vec![
        DdlOp::CreateControlTable(tenant),
        DdlOp::CreateControlTable(host),
        DdlOp::AddForeignKey(ddl::ForeignKey {
            table: id(HOST_TABLE)?,
            name: fk.clone(),
            columns: vec![id("tenant_id")?],
            ref_table: id(TENANT_TABLE)?,
            ref_columns: vec![id("id")?],
            on_delete: ddl::OnDelete::Cascade,
            replace: false,
        }),
        DdlOp::ValidateConstraint {
            table: id(HOST_TABLE)?,
            name: fk,
        },
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_are_lowercased_and_checked() {
        assert_eq!(
            normal_host("Acme.Example.COM."),
            Some("acme.example.com".into())
        );
        assert_eq!(normal_host("::1"), Some("::1".into()));
        assert_eq!(normal_host(""), None);
        assert_eq!(normal_host("."), None);
        assert_eq!(normal_host("a b"), None);
        assert_eq!(normal_host("a'b"), None);
        assert_eq!(normal_host(&"a".repeat(254)), None);
        assert!(normal_host(&"a".repeat(253)).is_some());
    }
}

// Appended at the end of the file: the suspended tenants the server's admission view reads.
mod activity;
pub use activity::{
    MAX_SUSPENDED_LIMIT, SUSPENDED, SUSPENDED_INDEX, SUSPENDED_MIGRATION, suspended_index,
};

// Appended: the installed schema version a server start reads without migrating.
mod schema_version;
pub use schema_version::{RELEASES_READ, SchemaVersion, UNSYNCED_CAP};

impl Control {
    /// [`Control::connect_with`] with `application` as the connection's `application_name`, over the
    /// URL's own: a server names its control connection [`SERVER_APPLICATION`].
    ///
    /// # Errors
    /// As [`Control::connect_with`].
    pub async fn connect_named(
        url: &str,
        limits: Limits,
        application: &'static str,
    ) -> Result<Self, DbError> {
        Self::open_named(url, limits, Some(application)).await
    }
}

// Appended: which hosts changed, for the server's host cache.
pub mod changes;
pub use changes::{CHANGE_TABLE, ChangeMark, ChangePage, HostChange, NextPage};
// Appended: the key check value of stored secrets (docs/decisions.md 7.6).
mod secret_check;
// Appended: the control relations of the isolation check, tied to the migrations (decisions 7.1).
mod isolation;
pub use isolation::{CONTROL_RELATIONS, control_relations};
// Appended: what the control connection's role reaches of the tenants' rows (decisions 7.1).
mod role;
pub use role::ControlRole;

// Appended: the columns a run made nullable (docs/decisions.md section 3 "A field made optional
// during a rolling deploy").
pub use migrator::{
    GUARD_FUNCTION, GUARD_STATE, MAX_RELAXED_LIMIT, Mark, OLDER_SERVER_APPLICATION,
    RELAXED_MARK_TABLE, RELAXED_TABLE, RelaxedColumn, RelaxedPage, relaxed_guard, relaxed_tables,
};
