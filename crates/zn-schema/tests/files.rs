//! File fields as references on Postgres 18 (docs/decisions.md 7.8 "A file field is a reference"):
//! a `file` field still in the empty `jsonb` handle an older planner gave it moves to a reference
//! without rewriting its table, a second plan changes nothing, and the filestore's tables and the
//! reference keep two tenants apart, as `zn_app` under row-level security.

#![cfg(test)]

mod common;

use std::collections::BTreeSet;
use std::error::Error;

use serde_json::json;
use zn_engine::manifest::Manifest;
use zn_engine::physical::Catalog;
use zn_schema::{Phase, Plan, PlanInput, Retired};
use zn_sql::Ident;
use zn_sql::admin::Admin;
use zn_sql::ddl::{AppRole, set_lock_timeout};
use zn_testkit::TestDb;

use common::{demo, field, field_key, model, text};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// `demo:item` with `name` and the field `photo` (stable id 2) of `kind`.
fn item(kind: &str) -> Vec<Manifest> {
    demo(&json!([model(
        "demo:item",
        1,
        &json!([
            text("name", 1),
            field("photo", 2, &json!({"kind": kind}), &json!({}))
        ]),
        &json!({})
    )]))
}

async fn apply(owner: &Admin, plan: &Plan) -> Result {
    owner
        .script(&set_lock_timeout(plan.lock_timeout_ms))
        .await?;
    for phase in [Phase::Expand, Phase::Contract] {
        for step in plan.steps.iter().filter(|s| s.phase == phase) {
            owner
                .script(&step.op.unit())
                .await
                .map_err(|e| format!("{}: {e}", step.note()))?;
        }
    }
    Ok(())
}

/// Fails with `label` and what was found unless `query` (one text value) yields `expected`.
async fn expect(conn: &Admin, label: &str, query: &str, expected: &str) -> Result {
    let check = format!(
        "DO $zn$ DECLARE got text := ({query}); BEGIN IF got IS DISTINCT FROM $e${expected}$e$ THEN \
         RAISE EXCEPTION 'got: %', coalesce(got, 'NULL'); END IF; END $zn$"
    );
    conn.script(&check)
        .await
        .map_err(|e| format!("{label}: {e}").into())
}

/// Runs `sql` as one tenant's transaction; the error's text when it fails (the transaction is
/// then rolled back, so the connection takes the next one).
async fn as_tenant(app: &Admin, tenant: i64, sql: &str) -> std::result::Result<(), String> {
    let ran = app
        .script(&format!(
            "BEGIN; SELECT set_config('zn.tenant_id', '{tenant}', true); {sql}; COMMIT"
        ))
        .await;
    if let Err(e) = ran {
        app.script("ROLLBACK").await.map_err(|r| r.to_string())?;
        return Err(e.to_string());
    }
    Ok(())
}

/// A fresh database with the filestore's tables, its owner and the application role.
async fn filestore() -> Result<(TestDb, Admin, AppRole)> {
    let t = TestDb::new("schema", "SELECT 1").await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let role_name = t
        .app_url()
        .split_whitespace()
        .find_map(|kv| kv.strip_prefix("user="))
        .ok_or("the app connection string names no user")?;
    let role = AppRole::new(Ident::new(role_name)?)?;
    for op in zn_sql::files::tables(&role)? {
        owner.script(&op.unit()).await?;
    }
    Ok((t, owner, role))
}

/// The plan from `installed` (recorded as `catalog`) to `target`.
fn plan(
    role: &AppRole,
    installed: &[Manifest],
    catalog: &Catalog,
    target: &[Manifest],
) -> Result<Plan> {
    Ok(zn_schema::plan(&PlanInput {
        installed,
        catalog,
        target,
        retired: &Retired::default(),
        app_role: role,
        path_indexes: Some(&BTreeSet::new()),
        path_indexes_recorded: None,
        older_files: false,
        numbered_held: true,
        ids: zn_schema::Ids::Held,
        keep_path_indexes: false,
    })?)
}

#[test]
fn a_file_handle_moves_to_a_reference_without_a_rewrite() -> Result {
    zn_sql::block_on(async {
        let (_t, owner, role) = filestore().await?;
        // As an older planner left it: the field in a `jsonb` column named after it. A `json`
        // field plans exactly that column; its state then reads as the `file` field it was.
        let install = plan(&role, &[], &Catalog::default(), &item("json"))?;
        apply(&owner, &install).await?;
        let catalog = common::catalog_after(&install, &Catalog::default());
        assert_eq!(
            catalog.field_column(
                &field_key("demo", 1, "demo", 2),
                &item("file")[0].models[0].fields[1]
            ),
            Ok(Ident::new("photo")?)
        );
        owner
            .script(
                "INSERT INTO demo_item (tenant_id, name) VALUES (1, 'one'), (2, 'two'); \
                 CREATE TABLE zn_t_before AS SELECT pg_relation_filenode('demo_item') AS node",
            )
            .await?;

        let installed = item("file");
        let upgrade = plan(&role, &installed, &catalog, &installed)?;
        apply(&owner, &upgrade).await?;
        expect(
            &owner,
            "nothing is rewritten",
            "SELECT (node = pg_relation_filenode('demo_item'))::text FROM zn_t_before",
            "true",
        )
        .await?;
        expect(
            &owner,
            "the handle stays retired beside the reference",
            "SELECT string_agg(column_name || ' ' || data_type, ',' ORDER BY column_name) \
             FROM information_schema.columns WHERE table_name = 'demo_item' \
             AND column_name IN ('photo', 'photo__file')",
            "photo jsonb,photo__file bigint",
        )
        .await?;
        expect(
            &owner,
            "the reference's key, restrict and validated",
            "SELECT string_agg(conname || ' ' || confdeltype::text || ' ' || convalidated::text, ',') \
             FROM pg_constraint WHERE conrelid = 'demo_item'::regclass AND contype = 'f'",
            "demo_item__photo__file__fk r true",
        )
        .await?;
        expect(
            &owner,
            "the reference's index, led by the tenant",
            "SELECT indexdef FROM pg_indexes WHERE indexname = 'demo_item__photo__file__ix'",
            "CREATE INDEX demo_item__photo__file__ix ON public.demo_item USING btree (tenant_id, photo__file)",
        )
        .await?;
        // A second run: the catalog records the reference, so nothing is left to do.
        let after = common::catalog_after(&upgrade, &catalog);
        let again = plan(&role, &installed, &after, &installed)?;
        assert!(
            again.steps.is_empty() && again.catalog.is_empty(),
            "{:?}",
            again.steps
        );
        Ok(())
    })?
}

#[test]
fn the_filestore_and_a_file_reference_keep_tenants_apart() -> Result {
    zn_sql::block_on(async {
        let (t, owner, role) = filestore().await?;
        apply(
            &owner,
            &plan(&role, &[], &Catalog::default(), &item("file"))?,
        )
        .await?;
        owner
            .script("INSERT INTO demo_item (tenant_id, name) VALUES (1, 'one'), (2, 'two')")
            .await?;
        // Two tenants, as `zn_app`: each tenant's blob and file, then the references.
        let app = Admin::connect(t.app_url()).await?;
        let hash = |b: u8| format!("'\\x{}'::bytea", format!("{b:02x}").repeat(32));
        for tenant in [1, 2] {
            as_tenant(
                &app,
                tenant,
                &format!(
                    "INSERT INTO zn_blob (tenant_id, sha256, size, type, state) \
                     VALUES ({tenant}, {}, 3, 'text/plain', 'pending'); \
                     INSERT INTO zn_file (tenant_id, blob_id, name, type, model, field, created_by) \
                     SELECT {tenant}, id, 'a.txt', 'text/plain', 'demo:item', 'demo:2', 7 FROM zn_blob",
                    hash(1)
                ),
            )
            .await?;
        }
        // One blob and one file per tenant, in insert order: the same bytes are a blob per tenant
        // (the hash is unique per tenant only).
        for table in ["zn_blob", "zn_file"] {
            expect(
                &owner,
                "one row per tenant",
                &format!(
                    "SELECT string_agg(tenant_id || ':' || id, ',' ORDER BY tenant_id) FROM {table}"
                ),
                "1:1,2:2",
            )
            .await?;
        }
        let (one, two) = (1, 2);
        as_tenant(
            &app,
            1,
            &format!("UPDATE demo_item SET photo__file = {one}"),
        )
        .await?;
        let other = as_tenant(
            &app,
            2,
            &format!("UPDATE demo_item SET photo__file = {one}"),
        )
        .await;
        assert!(
            other
                .as_ref()
                .is_err_and(|e| e.contains("demo_item__photo__file__fk")),
            "another tenant's file is refused by the composite key: {other:?}"
        );
        // Row-level security: a tenant sees only its own files and blobs.
        app.script("SELECT set_config('zn.tenant_id', '2', false)")
            .await?;
        expect(
            &app,
            "tenant 2 sees its own file only",
            "SELECT count(*)::text || ' ' || coalesce(min(id)::text, '-') FROM zn_file",
            &format!("1 {two}"),
        )
        .await?;
        expect(
            &app,
            "and its own blob only",
            "SELECT count(*)::text FROM zn_blob",
            "1",
        )
        .await?;
        // A held file cannot be deleted, nor its blob while a file names it.
        let held = as_tenant(&app, 1, &format!("DELETE FROM zn_file WHERE id = {one}")).await;
        assert!(held.is_err_and(|e| e.contains("demo_item__photo__file__fk")));
        let blob = as_tenant(&app, 2, "DELETE FROM zn_blob").await;
        assert!(blob.is_err_and(|e| e.contains("zn_file__blob_id__fk")));
        // A file naming another tenant's blob is refused by its composite key too.
        let cross = as_tenant(
            &app,
            2,
            "INSERT INTO zn_file (tenant_id, blob_id, name, type, model, field, created_by) \
             VALUES (2, 1, 'b.txt', 'text/plain', 'demo:item', 'demo:2', 7)",
        )
        .await;
        assert!(cross.is_err_and(|e| e.contains("zn_file__blob_id__fk")));
        Ok(())
    })?
}

#[test]
fn the_blob_checks_refuse_what_no_blob_holds() -> Result {
    zn_sql::block_on(async {
        let (t, _owner, _role) = filestore().await?;
        let app = Admin::connect(t.app_url()).await?;
        let hash = |b: u8| format!("'\\x{}'::bytea", format!("{b:02x}").repeat(32));
        // The checks: a hash of 31 bytes, a negative size, an unknown state or reason.
        for (bad, check) in [
            (
                format!("'\\x{}'::bytea, 3, 'pending', NULL", "ab".repeat(31)),
                "zn_blob__sha256__ck",
            ),
            (
                format!("{}, -1, 'pending', NULL", hash(2)),
                "zn_blob__size__ck",
            ),
            (
                format!("{}, 3, 'unknown', NULL", hash(3)),
                "zn_blob__state__ck",
            ),
            (
                format!("{}, 3, 'rejected', 'other'", hash(4)),
                "zn_blob__reason__ck",
            ),
        ] {
            let got = as_tenant(
                &app,
                1,
                &format!(
                    "INSERT INTO zn_blob (tenant_id, sha256, size, state, reason, type) \
                     SELECT 1, h, s, st, r, 'text/plain' FROM (VALUES ({bad})) AS v (h, s, st, r)"
                ),
            )
            .await;
            assert!(
                got.as_ref().is_err_and(|e| e.contains(check)),
                "{check}: {got:?}"
            );
        }
        Ok(())
    })?
}
