//! Shared setup for the database tests: a fresh database with the framework migrations applied as the
//! owner, one op per script like the server's runner, and an [`Auth`] connected as `zn_app`.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::error::Error;
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use zn_auth::{Auth, AuthConfig, Principal, PrincipalSource, Rate, framework_migrations};
use zn_sql::admin::Admin;
use zn_sql::ddl::AppRole;
use zn_sql::query::{Col, Cond, Select, TableRef, TenantId, Value};
use zn_sql::{Db, DbConfig, DbError, Ident};
use zn_testkit::TestDb;

pub type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

pub const T1: TenantId = TenantId(1);
pub const T2: TenantId = TenantId(2);
/// A passphrase that passes the single-factor rules.
pub const PASSWORD: &str = "maple orbit lantern seven";
pub const ADDRESS: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10));
/// Another client network: the user at home while `ADDRESS` attacks.
pub const ELSEWHERE: IpAddr = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 7));
/// Users 1 to 99 exist in every tenant; user 9 is inactive.
pub const INACTIVE: i64 = 9;
/// A broken principal source answers for user 98 with another tenant.
pub const MISROUTED: i64 = 98;

/// The template holds nothing: concurrent index builds cannot run inside the testkit's one-script
/// setup, so each test applies the migrations itself.
const SETUP: &str = "-- zn-auth: tables come from zn_auth::framework_migrations";

/// Roles and companies for every user below 100, except the inactive one.
#[derive(Debug, Clone, Copy)]
pub struct Fixture;

impl PrincipalSource for Fixture {
    type Grants = ();

    fn grants(&self, _: &Principal) -> Self::Grants {}

    fn load(
        &self,
        _db: &Db,
        tenant: TenantId,
        user: i64,
    ) -> impl Future<Output = std::result::Result<Option<Principal>, DbError>> + Send {
        let principal = (user > 0 && user < 100 && user != INACTIVE).then(|| Principal {
            tenant: if user == MISROUTED {
                TenantId(tenant.0 + 1000)
            } else {
                tenant
            },
            user,
            roles: vec!["contacts:user".to_owned()],
            company: 1,
            companies: vec![1],
            tz: zn_auth::UTC.to_owned(),
        });
        std::future::ready(Ok(principal))
    }
}

/// Generous limits, so tests trip only the limit they are about.
pub fn config() -> AuthConfig {
    AuthConfig {
        hash_concurrency: 4,
        per_login: Rate {
            burst: 100,
            per: Duration::from_secs(60),
        },
        per_network: Rate {
            burst: 1000,
            per: Duration::from_secs(60),
        },
        // Short, so refused sign-ins do not slow the suite; the floor has its own test.
        failure_floor: Duration::from_millis(20),
        ..AuthConfig::default()
    }
}

/// A fresh database with the auth tables and the audit log.
pub async fn database() -> Result<TestDb> {
    let t = TestDb::new("auth", SETUP).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let role = AppRole::new(Ident::new("zn_app")?)?;
    for migration in framework_migrations(&role)? {
        for op in &migration.ops {
            owner
                .script(&op.unit())
                .await
                .map_err(|e| format!("{}: {e}", migration.id))?;
        }
    }
    audit_log(&owner, &role).await?;
    Ok(t)
}

/// The longest a test's own database lane waits for a free connection. Only a guard against a hung
/// test: a test that runs more writers at once than the testkit's lane serves must not fail on the
/// production wait (`ZN-S327`) when a loaded runner is slow.
pub const PATIENT_WAIT: Duration = Duration::from_secs(60);

/// A handle on `t`'s database shaped like the testkit's (three writers, two per tenant) whose lane
/// waits [`PATIENT_WAIT`], for tests that start more concurrent writers than the lane has.
pub async fn patient_db(t: &TestDb) -> Result<Db> {
    let mut config = DbConfig::new(t.app_url());
    config.readers = 1;
    config.writers = 3;
    config.scanners = 3;
    config.waits.per_tenant = 2;
    config.waits.connection = PATIENT_WAIT;
    Ok(Db::connect(&config).await?)
}

pub fn auth(t: &TestDb, config: AuthConfig) -> Result<Auth<Fixture>> {
    Ok(Auth::new(t.db().clone(), Fixture, config)?)
}

fn ident(name: &str) -> Ident {
    Ident::new(name).expect("test identifier")
}

/// One column of the credential of `login`, read as `zn_app`.
pub async fn credential_value(
    db: &Db,
    tenant: TenantId,
    login: &str,
    column: &str,
) -> Result<Option<Value>> {
    let c = ident("c");
    let rows = db
        .select(&Select {
            tenant,
            from: TableRef {
                table: ident("zn_credential"),
                alias: c.clone(),
            },
            columns: vec![Col {
                alias: c.clone(),
                column: ident(column),
            }],
            filter: Cond::Cmp {
                col: Col {
                    alias: c,
                    column: ident("login"),
                },
                op: zn_sql::query::CmpOp::Eq,
                value: Value::Text(login.to_owned()),
            },
            order: vec![],
            limit: Some(1),
            offset: None,
        })
        .await?;
    Ok(rows
        .into_iter()
        .next()
        .and_then(|r| r.into_iter().next().flatten()))
}

/// `(prefix, failed_count)` of every failure row of `user`, read as `zn_app`, sorted by prefix.
pub async fn network_counts(db: &Db, tenant: TenantId, user: i64) -> Result<Vec<(String, i64)>> {
    let f = ident("f");
    let column = |name| Col {
        alias: f.clone(),
        column: ident(name),
    };
    let rows = db
        .select(&Select {
            tenant,
            from: TableRef {
                table: ident("zn_login_failure"),
                alias: f.clone(),
            },
            columns: vec![column("prefix"), column("failed_count")],
            filter: Cond::Cmp {
                col: column("user"),
                op: zn_sql::query::CmpOp::Eq,
                value: Value::Int(user),
            },
            order: vec![zn_sql::query::OrderBy {
                col: column("prefix"),
                dir: zn_sql::query::Dir::Asc,
                nulls_first: false,
            }],
            limit: Some(100),
            offset: None,
        })
        .await?;
    rows.into_iter()
        .map(|r| match r.as_slice() {
            [Some(Value::Text(p)), Some(Value::Int(n))] => Ok((p.clone(), *n)),
            other => Err(format!("failure row: {other:?}").into()),
        })
        .collect()
}

pub async fn failed_count(db: &Db, tenant: TenantId, login: &str) -> Result<i64> {
    match credential_value(db, tenant, login, "failed_count").await? {
        Some(Value::Int(n)) => Ok(n),
        other => Err(format!("failed_count: {other:?}").into()),
    }
}

/// Runs `query` (one value) as the role behind `conn` and fails unless it yields `expected`.
pub async fn expect(conn: &Admin, label: &str, query: &str, expected: &str) -> Result {
    let check = format!(
        "DO $zn$ DECLARE got text := ({query}); BEGIN IF got IS DISTINCT FROM $e${expected}$e$ THEN \
         RAISE EXCEPTION 'got: %', coalesce(got, 'NULL'); END IF; END $zn$"
    );
    conn.script(&check)
        .await
        .map_err(|e| format!("{label}: {e}").into())
}

/// Tenants 1 to this exist, each with its audit head.
pub const TENANTS: i64 = 16;

/// The tenant table with tenants 1 to [`TENANTS`], `zn_guard` and the audit log, which makes each
/// tenant's audit head: a password change writes its audit record (docs/decisions.md 7.7).
async fn audit_log(owner: &Admin, app: &AppRole) -> Result {
    let audit_role = std::env::var("ZN_TEST_PG_AUDIT")
        .unwrap_or_else(|_| zn_sql::audit_role::DEFAULT_AUDIT_ROLE.to_owned());
    let audit_role = AppRole::new(Ident::new(&audit_role)?)?;
    for op in zn_sql::control::tenant_tables(None)? {
        owner.script(&op.unit()).await?;
    }
    owner
        .script(&format!(
            "INSERT INTO zn_tenant (name) SELECT 't' || i FROM generate_series(1, {TENANTS}) AS i"
        ))
        .await?;
    let audit =
        zn_sql::audit::framework_migrations(app, &audit_role, zn_sql::partition::Month::now())?;
    for migration in zn_sql::wave::framework_migrations(app)?
        .into_iter()
        .chain(audit)
    {
        for op in &migration.ops {
            owner.script(&op.unit()).await?;
        }
    }
    Ok(())
}

/// An operator's command setting a password of a `people:user` record, outside a request.
pub fn by() -> zn_auth::SetBy<'static> {
    zn_auth::SetBy {
        actor: None,
        via: zn_sql::audit::Via::cli("tests").expect("an operator name"),
        model: "people:user",
        host: None,
    }
}
