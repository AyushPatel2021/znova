//! The auth tables are tenant tables like any other: forced row-level security, keys led by
//! `tenant_id`, and `zn_app` sees nothing without the tenant setting.

mod common;

use common::{ADDRESS, PASSWORD, Result, T1, T2, auth, config, database, expect};
use zn_sql::admin::Admin;

const TABLES: [&str; 3] = ["zn_credential", "zn_session", "zn_login_failure"];

#[tokio::test]
async fn row_level_security_hides_other_tenants_from_the_app_role() -> Result {
    let t = database().await?;
    let a = auth(&t, config())?;
    a.set_password(T1, 7, "ada@example.org", PASSWORD, false, &common::by())
        .await?;
    a.set_password(T2, 8, "bo@example.org", PASSWORD, false, &common::by())
        .await?;
    a.login(T1, "ada@example.org", PASSWORD, ADDRESS).await?;
    a.login(T2, "bo@example.org", PASSWORD, ADDRESS).await?;
    // One failure each, after the successes (a success deletes its network's failure row).
    let wrong = "not the right passphrase";
    assert!(
        a.login(T1, "ada@example.org", wrong, ADDRESS)
            .await
            .is_err()
    );
    assert!(a.login(T2, "bo@example.org", wrong, ADDRESS).await.is_err());

    let owner = Admin::connect(t.owner_url()).await?;
    for table in TABLES {
        expect(
            &owner,
            table,
            &format!(
                "SELECT relrowsecurity::text || ',' || relforcerowsecurity::text FROM pg_class WHERE relname = '{table}'"
            ),
            "true,true",
        )
        .await?;
        expect(
            &owner,
            &format!("{table} policy"),
            &format!("SELECT count(*)::text FROM pg_policy p JOIN pg_class c ON c.oid = p.polrelid WHERE c.relname = '{table}'"),
            "1",
        )
        .await?;
        expect(
            &owner,
            &format!("{table} rows"),
            &format!("SELECT count(*)::text FROM {table}"),
            "2",
        )
        .await?;
    }
    expect(
        &owner,
        "keys",
        "SELECT string_agg(indexrelid::regclass::text || ':' || pg_get_indexdef(indexrelid), ' | ' ORDER BY indexrelid::regclass::text) \
         FROM pg_index WHERE indrelid IN ('zn_credential'::regclass, 'zn_session'::regclass, 'zn_login_failure'::regclass)",
        "zn_credential__login__pk:CREATE UNIQUE INDEX zn_credential__login__pk ON public.zn_credential USING btree (tenant_id, login) | \
         zn_credential__user__uq:CREATE UNIQUE INDEX zn_credential__user__uq ON public.zn_credential USING btree (tenant_id, \"user\") | \
         zn_login_failure__prefix__pk:CREATE UNIQUE INDEX zn_login_failure__prefix__pk ON public.zn_login_failure USING btree (tenant_id, \"user\", prefix) | \
         zn_session__token_sha256__pk:CREATE UNIQUE INDEX zn_session__token_sha256__pk ON public.zn_session USING btree (tenant_id, token_sha256) | \
         zn_session__user__ix:CREATE INDEX zn_session__user__ix ON public.zn_session USING btree (tenant_id, \"user\")",
    )
    .await?;
    expect(
        &owner,
        "foreign keys",
        "SELECT string_agg(conname || ':' || pg_get_constraintdef(oid) || ':' || convalidated::text, ' | ' ORDER BY conname) \
         FROM pg_constraint WHERE contype = 'f' AND conrelid IN ('zn_credential'::regclass, \
         'zn_session'::regclass, 'zn_login_failure'::regclass)",
        "zn_login_failure__user__fk:FOREIGN KEY (tenant_id, \"user\") REFERENCES zn_credential(tenant_id, \"user\") ON DELETE CASCADE:true | \
         zn_session__user__fk:FOREIGN KEY (tenant_id, \"user\") REFERENCES zn_credential(tenant_id, \"user\") ON DELETE CASCADE:true",
    )
    .await?;

    let app = Admin::connect(t.app_url()).await?;
    expect(
        &app,
        "app role",
        "SELECT rolsuper::text || ',' || rolbypassrls::text FROM pg_roles WHERE rolname = current_user",
        "false,false",
    )
    .await?;
    for table in TABLES {
        expect(
            &app,
            &format!("{table} without tenant"),
            &format!("SELECT count(*)::text FROM {table}"),
            "0",
        )
        .await?;
    }
    app.script(
        "BEGIN; SELECT set_config('zn.tenant_id', '1', true); \
         DO $zn$ BEGIN IF (SELECT count(*) FROM zn_session WHERE tenant_id = 2) <> 0 \
         OR (SELECT count(*) FROM zn_credential) <> 1 THEN RAISE EXCEPTION 'tenant 2 visible'; END IF; END $zn$; \
         COMMIT",
    )
    .await?;
    // Writing another tenant's row is refused by the policy's WITH CHECK.
    let denied = app
        .script(
            "BEGIN; SELECT set_config('zn.tenant_id', '1', true); \
             INSERT INTO zn_credential (tenant_id, \"user\", login, password_hash) VALUES (2, 99, 'x', 'y'); COMMIT",
        )
        .await;
    assert!(denied.is_err(), "cross-tenant insert must fail");
    Ok(())
}
