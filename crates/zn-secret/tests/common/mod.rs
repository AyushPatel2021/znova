//! What every secret test database needs besides the secret tables: the tenants, `zn_guard` and the
//! audit log with each tenant's head, so `set` and `delete` write their audit records
//! (docs/decisions.md 7.7).
#![allow(dead_code, reason = "each test file uses a different subset")]

use std::error::Error;

use zn_sql::admin::Admin;
use zn_sql::audit;
use zn_sql::control::{self, Migrator};
use zn_sql::ddl::{AppRole, FrameworkMigration};
use zn_sql::query::{Col, Cond, Dir, OrderBy, Select, TableRef, TenantId, Value};
use zn_sql::{Db, Ident};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// The tenants made, ids 1 to this: every id a secret test uses.
pub const TENANTS: i64 = 40;

/// The application role (`ZN_TEST_PG_APP`, `zn_app` by default).
pub fn app_role() -> Result<AppRole> {
    role("ZN_TEST_PG_APP", "zn_app")
}

fn role(var: &str, default: &str) -> Result<AppRole> {
    let name = std::env::var(var).unwrap_or_else(|_| default.to_owned());
    Ok(AppRole::new(Ident::new(&name)?)?)
}

/// Applies the tenant tables (with tenants 1 to [`TENANTS`]), `zn_guard` and the audit log, which
/// makes every tenant's head; the caller holds the migration lock.
pub async fn audited(m: &Migrator, owner: &Admin) -> Result {
    let app = app_role()?;
    m.apply(&FrameworkMigration {
        id: "test-0001-tenants",
        ops: control::tenant_tables(None)?,
    })
    .await?;
    owner
        .script(&format!(
            "INSERT INTO zn_tenant (name) SELECT 't' || i FROM generate_series(1, {TENANTS}) AS i"
        ))
        .await?;
    for migration in zn_sql::wave::framework_migrations(&app)? {
        m.apply(&migration).await?;
    }
    let audit_role = role("ZN_TEST_PG_AUDIT", zn_sql::audit_role::DEFAULT_AUDIT_ROLE)?;
    for migration in
        audit::framework_migrations(&app, &audit_role, zn_sql::partition::Month::now())?
    {
        m.apply(&migration).await?;
    }
    Ok(())
}

/// `tenant`'s audit records as the application role reads them, in `seq` order: `kind`, `actor`,
/// `via` and `subject` (the writer derived each from the body).
pub async fn records(db: &Db, tenant: TenantId) -> Result<Vec<Vec<Option<Value>>>> {
    let alias = Ident::new("a")?;
    let col = |c: &str| -> Result<Col> {
        Ok(Col {
            alias: alias.clone(),
            column: Ident::new(c)?,
        })
    };
    Ok(db
        .select(&Select {
            tenant,
            from: TableRef {
                table: Ident::new(audit::LOG_TABLE)?,
                alias: alias.clone(),
            },
            columns: ["kind", "actor", "via", "subject"]
                .iter()
                .map(|c| col(c))
                .collect::<Result<_>>()?,
            filter: Cond::True,
            order: vec![OrderBy {
                col: col("seq")?,
                dir: Dir::Asc,
                nulls_first: false,
            }],
            limit: Some(1000),
            offset: None,
        })
        .await?)
}

/// Whether any audit body of the database holds `text`, read by the owner (row-level security
/// does not apply to it). The statement succeeds only when the answer is `held`, so an error of
/// any other kind fails the caller's check either way.
pub async fn bodies_hold(owner: &Admin, text: &str, held: bool) -> Result {
    let quoted = text.replace('\'', "''");
    let condition = if held { "NOT EXISTS" } else { "EXISTS" };
    owner
        .script(&format!(
            "DO $$ BEGIN IF {condition} (SELECT 1 FROM zn_audit WHERE position(convert_to('{quoted}', \
             'UTF8') IN body) > 0) THEN RAISE EXCEPTION 'the audit bodies do not hold as expected'; \
             END IF; END $$"
        ))
        .await?;
    Ok(())
}

/// `tenant`'s chain verifies and holds `records` records.
pub async fn verified(db: &Db, tenant: TenantId, records: u64) -> Result {
    let v = audit::verify(
        db,
        tenant,
        audit::VerifyPage::DEFAULT,
        audit::VerifyStatement::DEFAULT,
        audit::KEEP.from_vars(|_| None)?,
        None,
    )
    .await?;
    assert_eq!(
        (v.records, v.broken),
        (records, None),
        "tenant {}",
        tenant.0
    );
    Ok(())
}
