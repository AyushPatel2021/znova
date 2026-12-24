//! A fresh database with the auth tables and the audit log for the unit tests that need one (the
//! integration tests in `tests/` have their own copy in `tests/common`).

use std::error::Error;

use zn_sql::admin::Admin;
use zn_sql::ddl::AppRole;
use zn_sql::query::TenantId;
use zn_sql::{Db, Ident};
use zn_testkit::TestDb;

use crate::framework_migrations;

mod audit_log;

use audit_log::audit_log;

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

    /// Runs `sql` as the owner (a test taking a right away from the application role).
    pub(crate) async fn as_owner(&self, sql: &str) -> Result {
        let owner = Admin::connect(self.0.owner_url()).await?;
        owner.script(sql).await?;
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

/// An operator's command setting a password of a `people:user` record, outside a request.
pub(crate) fn by() -> crate::SetBy<'static> {
    crate::SetBy {
        actor: None,
        via: zn_sql::audit::Via::cli("tests").expect("an operator name"),
        model: "people:user",
        host: None,
    }
}
