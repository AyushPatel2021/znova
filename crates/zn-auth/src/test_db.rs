//! A fresh database with the auth tables and the audit log for the unit tests that need one (the
//! integration tests in `tests/` have their own copy in `tests/common`).

use std::error::Error;

use zn_sql::admin::Admin;
use zn_sql::ddl::AppRole;
use zn_sql::query::TenantId;
use zn_sql::{Db, Ident};
use zn_testkit::TestDb;

use crate::framework_migrations;

pub(crate) type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

pub(crate) const T1: TenantId = TenantId(1);

/// The template holds nothing: concurrent index builds cannot share the testkit's one-script setup.
const SETUP: &str = "-- zn-auth unit tests: tables come from framework_migrations";

pub(crate) struct Fresh(TestDb);

impl Fresh {
    /// Connected as `zn_app`.
    pub(crate) fn db(&self) -> &Db {
        self.0.db()
    }

    /// Deletes every credential as the owner (sessions and failures cascade).
    pub(crate) async fn delete_credentials(&self) -> Result {
        let owner = Admin::connect(self.0.owner_url()).await?;
        owner.script("DELETE FROM zn_credential").await?;
        Ok(())
    }
}

pub(crate) async fn database() -> Result<Fresh> {
    let t = TestDb::new("authunit", SETUP).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let role = AppRole::new(Ident::new("zn_app")?)?;
    for migration in framework_migrations(&role)? {
        for op in &migration.ops {
            owner.script(&op.unit()).await?;
        }
    }
    audit_log(&owner, &role).await?;
    Ok(Fresh(t))
}

/// Tenants 1 to this exist, each with its audit head.
pub(crate) const TENANTS: i64 = 16;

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
pub(crate) fn by() -> crate::SetBy<'static> {
    crate::SetBy {
        actor: None,
        via: zn_sql::audit::Via::cli("tests").expect("an operator name"),
        model: "people:user",
        host: None,
    }
}
