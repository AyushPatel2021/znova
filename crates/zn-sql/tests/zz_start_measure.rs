//! Throwaway measurement, never committed: the start's check over 10,000 tenant tables, without and with a key trigger.
mod common;
use common::id;
use std::error::Error;
use std::time::Instant;
use zn_sql::admin::Admin;
use zn_sql::control::{self, Control, Migrator};
use zn_sql::ddl::{AppRole, DdlOp, FrameworkMigration, NumberKey};
use zn_testkit::TestDb;
type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

async fn time(url: &str, login: &str, what: &str) -> Result<String> {
    let who = id(login);
    let c = Control::connect(url).await?;
    c.ping().await?;
    let mut ms = Vec::new();
    for _ in 0..15 {
        let at = Instant::now();
        let seen = c.role_outside_app_set(&who, false).await?;
        ms.push(at.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(seen, None, "{what}");
    }
    let cold = ms[0];
    ms.sort_by(f64::total_cmp);
    Ok(format!(
        "{what}: first {cold:.1} ms, min {:.1}, median {:.1}, max {:.1}\n",
        ms[0], ms[7], ms[14]
    ))
}

#[tokio::test]
async fn measure() -> Result {
    let t = TestDb::new("sql", "SELECT 1").await?;
    let app = std::env::var("ZN_TEST_PG_APP").unwrap_or_else(|_| "zn_app".to_owned());
    let admin = Admin::connect(t.owner_url()).await?;
    admin
        .script(&format!(
            "ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON TABLES FROM {app};\
         ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON SEQUENCES FROM {app}"
        ))
        .await?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.ensure_ledger().await?;
    m.apply(&FrameworkMigration {
        id: "test-0001-tenants",
        ops: control::tenant_tables(None)?,
    })
    .await?;
    for entry in zn_sql::num_key::framework_migrations(&AppRole::new(id(&app))?)? {
        m.apply(&entry).await?;
    }
    let login = format!("{}_nk", t.name());
    let (policy, expr) = (zn_sql::ddl::TENANT_POLICY, zn_sql::TENANT_POLICY_EXPR);
    admin
        .script(&format!(
            "CREATE ROLE \"{login}\" LOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT"
        ))
        .await?;
    let n = 10_000;
    for lo in (0..n).step_by(250) {
        let sql: String = (lo..lo + 250).map(|i| format!(
            "CREATE TABLE m{i}_order (tenant_id bigint NOT NULL, id bigint GENERATED ALWAYS AS IDENTITY, price numeric, price__nk bytea, PRIMARY KEY (tenant_id, id)); \
             ALTER TABLE m{i}_order ENABLE ROW LEVEL SECURITY, FORCE ROW LEVEL SECURITY; \
             CREATE POLICY \"{policy}\" ON m{i}_order USING ({expr}) WITH CHECK ({expr}); \
             GRANT SELECT, INSERT, UPDATE ON m{i}_order TO \"{login}\";")).collect();
        admin.script(&sql).await?;
    }
    admin.script("ANALYZE pg_class; ANALYZE pg_proc; ANALYZE pg_trigger; ANALYZE pg_attribute; ANALYZE pg_policy; ANALYZE pg_depend").await?;
    let mut seen = time(t.owner_url(), &login, "10,000 tables, no trigger").await?;
    let old = std::env::var("MUTANT").is_ok_and(|v| v == "oldcheck");
    if !old {
        for lo in (0..n).step_by(250) {
            let mut sql = String::new();
            for i in lo..lo + 250 {
                let key = DdlOp::NumberKey(NumberKey::new(
                    id(&format!("m{i}_order__price__nk")),
                    id(&format!("m{i}_order")),
                    id("price"),
                    id("price__nk"),
                )?);
                sql.push_str(&key.statements().join("; "));
                sql.push(';');
            }
            admin.script(&sql).await?;
        }
        seen += &time(
            t.owner_url(),
            &login,
            "10,000 tables, a key trigger on each, old statistics",
        )
        .await?;
        admin.script("ANALYZE pg_class; ANALYZE pg_proc; ANALYZE pg_trigger; ANALYZE pg_attribute; ANALYZE pg_policy; ANALYZE pg_depend").await?;
        seen += &time(
            t.owner_url(),
            &login,
            "10,000 tables, a key trigger on each, fresh statistics",
        )
        .await?;
    }
    m.unlock().await?;
    admin
        .script(&format!("DROP OWNED BY \"{login}\"; DROP ROLE \"{login}\""))
        .await?;
    panic!("\n{seen}");
}
