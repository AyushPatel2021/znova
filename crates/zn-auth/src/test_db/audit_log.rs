//! The audit log for the test databases, shared by the unit tests (`src/test_db.rs`) and the
//! integration tests (`tests/common`, through `#[path]`): a password change writes its audit record
//! (docs/decisions.md 7.7).

use zn_sql::Ident;
use zn_sql::admin::Admin;
use zn_sql::ddl::AppRole;

/// Tenants 1 to this exist, each with its audit head.
pub const TENANTS: i64 = 16;

/// The tenant table with tenants 1 to [`TENANTS`], `zn_guard` and the audit log, which makes each
/// tenant's audit head.
///
/// # Errors
/// A role name that is no identifier, or the database's error.
pub async fn audit_log(owner: &Admin, app: &AppRole) -> Result<(), Box<dyn std::error::Error>> {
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
