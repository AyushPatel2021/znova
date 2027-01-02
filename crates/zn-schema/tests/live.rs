//! Proves the planned DDL on Postgres 18 through `zn-testkit`: the every-kind install and its upgrade
//! are applied as the owner, one op per script like the executor, expand before contract. Then the
//! catalog is checked (composite foreign keys, `SET NULL (col)`, forced row-level security, named keys
//! and sequences, the planned indexes, grants), and isolation is exercised as `zn_app`.

#![cfg(test)]

mod common;

use std::collections::BTreeSet;
use std::error::Error;

use zn_engine::manifest::Manifest;
use zn_engine::physical::Catalog;
use zn_schema::{PathIndex, Phase, Plan, PlanInput, Retired};
use zn_sql::admin::Admin;
use zn_sql::ddl::{AppRole, DdlOp, set_lock_timeout};
use zn_sql::query::{Col, Cond, Insert, Select, TableRef, TenantId, Value};
use zn_sql::{Db, Ident};
use zn_testkit::TestDb;

use common::{fixture, upgrade_retired};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// Applies one phase as the owner, each op on its own like the executor (a concurrent index build
/// cannot share a multi-statement script).
async fn apply(owner: &Admin, plan: &Plan, phase: Phase) -> Result {
    owner
        .script(&set_lock_timeout(plan.lock_timeout_ms))
        .await?;
    for step in plan.steps.iter().filter(|s| s.phase == phase) {
        if let Err(e) = owner.script(&step.op.unit()).await {
            return Err(format!("{}: {e}", step.note()).into());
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

/// Index and foreign key names the plans leave in place, beside the filestore's (`files`).
fn planned(plans: &[&Plan], files: &[DdlOp]) -> (BTreeSet<String>, BTreeSet<String>) {
    let (mut indexes, mut fks) = (BTreeSet::new(), BTreeSet::new());
    let steps = plans.iter().flat_map(|p| &p.steps).map(|s| &s.op);
    for op in files.iter().chain(steps) {
        match op {
            DdlOp::CreateIndex(index) => {
                indexes.insert(index.name.as_str().to_owned());
            }
            DdlOp::DropIndex { name } => {
                indexes.remove(name.as_str());
            }
            DdlOp::AddForeignKey(fk) => {
                fks.insert(fk.name.as_str().to_owned());
            }
            DdlOp::DropConstraint { name, .. } => {
                fks.remove(name.as_str());
            }
            _ => {}
        }
    }
    (indexes, fks)
}

fn joined(names: &BTreeSet<String>) -> String {
    names
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(",")
}

#[test]
fn planned_ddl_runs_on_postgres() -> Result {
    zn_sql::block_on(async {
        let t = TestDb::new("schema", "SELECT 1").await?;
        let owner = Admin::connect(t.owner_url()).await?;
        // The plan grants to the role zn-testkit connects as, read from its connection string.
        let role_name = t
            .app_url()
            .split_whitespace()
            .find_map(|kv| kv.strip_prefix("user="))
            .ok_or("the app connection string names no user")?;
        let role = AppRole::new(Ident::new(role_name)?)?;
        // The testkit template grants the app role every future table; take that back so the plan's
        // own GRANTs are the only source of access this test sees.
        owner
            .script(&format!(
                "ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON TABLES FROM {role};\
                 ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON SEQUENCES FROM {role}"
            ))
            .await?;
        let plan = |installed: &[Manifest],
                    catalog: &Catalog,
                    target: &[Manifest],
                    retired: &Retired,
                    held: BTreeSet<PathIndex>| {
            zn_schema::plan(&PlanInput {
                installed,
                catalog,
                target,
                retired,
                app_role: &role,
                path_indexes: Some(&held),
                path_indexes_recorded: None,
                older_files: false,
                numbered_held: true,
                ids: zn_schema::Ids::Held,
                keep_path_indexes: false,
            })
            .map_err(|e| e.to_string())
        };
        // The filestore's tables, which every `file` field references (framework migration
        // `files-0001-tables`).
        let files = zn_sql::files::tables(&role)?;
        for op in &files {
            owner.script(&op.unit()).await?;
        }
        let installed = fixture("every_kind");
        let install = plan(
            &[],
            &Catalog::default(),
            &installed,
            &Retired::default(),
            BTreeSet::new(),
        )?;
        apply(&owner, &install, Phase::Expand).await?;
        apply(&owner, &install, Phase::Contract).await?;
        let catalog = common::catalog_after(&install, &Catalog::default());
        let upgrade = plan(
            &installed,
            &catalog,
            &fixture("upgrade"),
            &upgrade_retired(),
            common::paths_after(&install, &BTreeSet::new()),
        )?;
        // Expand runs while the old release still serves; contract only after it stopped.
        apply(&owner, &upgrade, Phase::Expand).await?;
        old_release_still_works(&t, &owner).await?;
        apply(&owner, &upgrade, Phase::Contract).await?;

        check_tables(&owner, role.ident().as_str()).await?;
        check_keys(&owner, role.ident().as_str(), &[&install, &upgrade], &files).await?;
        check_indexes(&owner, &[&install, &upgrade], &files).await?;
        check_isolation(&t, &owner).await
    })?
}

/// Between expand and contract the old release still runs: it inserts without the fields it does
/// not know and relies on the default the new release removes, which must still be in place.
async fn old_release_still_works(t: &TestDb, owner: &Admin) -> Result {
    let tx = t.db().begin(TenantId(1)).await?;
    // The amount's currency is a required reference (`ZN-E473`), so the item names a unit.
    let unit = tx
        .insert(&Insert {
            tenant: TenantId(1),
            table: ident("demo_unit")?,
            alias: ident("demo_unit")?,
            columns: vec![ident("code")?],
            computed: Vec::new(),
            rows: vec![vec![Some(Value::Text("old".into()))]],
            returning: vec![ident("id")?],
            money: Vec::new(),
        })
        .await?;
    let unit = match unit.as_slice() {
        [row] => match row.as_slice() {
            [Some(Value::Int(id))] => *id,
            other => return Err(format!("unexpected unit id {other:?}").into()),
        },
        other => return Err(format!("expected one unit, got {}", other.len()).into()),
    };
    let rows = tx
        .insert(&Insert {
            tenant: TenantId(1),
            table: ident("demo_item")?,
            alias: ident("demo_item")?,
            columns: vec![ident("title")?, ident("unit")?],
            computed: Vec::new(),
            rows: vec![vec![
                Some(Value::Text("written by the old release".into())),
                Some(Value::Int(unit)),
            ]],
            returning: vec![ident("id")?],
            money: Vec::new(),
        })
        .await?;
    tx.commit().await?;
    let id = match rows.as_slice() {
        [row] => match row.as_slice() {
            [Some(Value::Int(id))] => *id,
            other => return Err(format!("unexpected id {other:?}").into()),
        },
        other => return Err(format!("expected one row, got {}", other.len()).into()),
    };
    expect(
        owner,
        "the old release still gets the default the contract phase removes",
        &format!("SELECT due::text FROM demo_item WHERE id = {id}"),
        "2026-12-31",
    )
    .await
}

async fn check_tables(owner: &Admin, role: &str) -> Result {
    let tables =
        "FROM pg_class c WHERE c.relnamespace = 'public'::regnamespace AND c.relkind = 'r'";
    expect(
        owner,
        "7 model tables, 2 link tables, 1 retired table kept, the 4 filestore tables",
        &format!("SELECT count(*)::text {tables}"),
        "14",
    )
    .await?;
    expect(
        owner,
        "every table forces row-level security",
        &format!("SELECT coalesce(string_agg(relname::text, ','), '') {tables} AND NOT (relrowsecurity AND relforcerowsecurity)"),
        "",
    )
    .await?;
    expect(
        owner,
        "one tenant policy per table",
        "SELECT count(*)::text FROM pg_policy WHERE polname = 'tenant'",
        "14",
    )
    .await?;
    expect(
        owner,
        "the app role may read and write every table",
        &format!("SELECT coalesce(string_agg(relname::text, ','), '') {tables} AND NOT has_table_privilege('{role}', c.oid, 'SELECT, INSERT, UPDATE, DELETE')"),
        "",
    )
    .await?;
    expect(
        owner,
        "the retired required field no longer blocks inserts",
        "SELECT is_nullable::text FROM information_schema.columns WHERE table_name = 'demo_item' AND column_name = 'phone'",
        "YES",
    )
    .await?;
    expect(
        owner,
        "the removed default is gone after the contract phase",
        "SELECT (column_default IS NULL)::text FROM information_schema.columns WHERE table_name = 'demo_item' AND column_name = 'due'",
        "true",
    )
    .await?;
    expect(
        owner,
        "a reserved word is a planned column",
        "SELECT count(*)::text FROM pg_attribute WHERE attrelid = 'demo_tag'::regclass AND attname = 'order'",
        "1",
    )
    .await
}

async fn check_keys(owner: &Admin, role: &str, plans: &[&Plan], files: &[DdlOp]) -> Result {
    let attname = |rel: &str, num: &str| {
        format!("(SELECT attname FROM pg_attribute WHERE attrelid = {rel} AND attnum = {num})")
    };
    let (_, fks) = planned(plans, files);
    expect(
        owner,
        "the foreign keys are exactly the planned ones",
        "SELECT coalesce(string_agg(conname::text, ',' ORDER BY conname::text), '') FROM pg_constraint WHERE contype = 'f'",
        &joined(&fks),
    )
    .await?;
    expect(
        owner,
        "every foreign key is (tenant_id, column) to (tenant_id, id) and validated",
        &format!(
            "SELECT coalesce(string_agg(conname::text, ','), '') FROM pg_constraint c WHERE contype = 'f' AND NOT \
             (array_length(conkey, 1) = 2 AND {} = 'tenant_id' AND {} = 'tenant_id' AND convalidated)",
            attname("c.conrelid", "c.conkey[1]"),
            attname("c.confrelid", "c.confkey[1]")
        ),
        "",
    )
    .await?;
    expect(
        owner,
        "SET NULL clears only the reference column; parent moved to restrict; the retired origin key is gone",
        "SELECT string_agg(conname || ' ' || confdeltype::text || ' ' || coalesce((SELECT string_agg(attname, ',') \
         FROM pg_attribute WHERE attrelid = c.conrelid AND attnum = ANY (c.confdelsetcols)), '-'), ';' ORDER BY conname::text) \
         FROM pg_constraint c WHERE contype = 'f' AND conrelid = 'demo_item'::regclass",
        "demo_item__attachment__file__fk r -;demo_item__group__fk n group;demo_item__owner_tag__fk n owner_tag;\
         demo_item__parent__fk r -;demo_item__unit__fk r -",
    )
    .await?;
    expect(
        owner,
        "every check constraint is validated",
        "SELECT coalesce(string_agg(conname::text, ','), '') FROM pg_constraint WHERE contype = 'c' AND NOT convalidated",
        "",
    )
    .await?;
    expect(
        owner,
        "every primary key is named <table>__id__pk or <link>__link__pk",
        "SELECT count(*) || ' ' || count(*) FILTER (WHERE conname LIKE '%\\_\\_pk') FROM pg_constraint \
         WHERE contype = 'p' AND connamespace = 'public'::regnamespace",
        "14 14",
    )
    .await?;
    expect(
        owner,
        "every identity sequence is named <table>__id__seq and usable by the app role",
        &format!(
            "SELECT count(*) || ' ' || count(*) FILTER (WHERE relname LIKE '%\\_\\_id\\_\\_seq' \
             AND has_sequence_privilege('{role}', oid, 'USAGE, SELECT')) FROM pg_class \
             WHERE relnamespace = 'public'::regnamespace AND relkind = 'S'"
        ),
        "10 10",
    )
    .await
}

async fn check_indexes(owner: &Admin, plans: &[&Plan], files: &[DdlOp]) -> Result {
    let (indexes, _) = planned(plans, files);
    let from = "FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE c.relnamespace = 'public'::regnamespace";
    expect(
        owner,
        "the indexes are exactly the planned ones",
        &format!("SELECT string_agg(c.relname::text, ',' ORDER BY c.relname::text) {from} AND NOT i.indisprimary"),
        &joined(&indexes),
    )
    .await?;
    expect(
        owner,
        "every index is valid and led by tenant_id",
        &format!(
            "SELECT coalesce(string_agg(c.relname::text, ','), '') {from} AND NOT (i.indisvalid AND \
             (SELECT attname FROM pg_attribute WHERE attrelid = i.indrelid AND attnum = i.indkey[0]) = 'tenant_id')"
        ),
        "",
    )
    .await
}

fn ident(name: &str) -> Result<Ident> {
    Ok(Ident::new(name)?)
}

/// The ids of `table` the database lets `tenant` read, through the query model as `zn_app`.
async fn ids(db: &Db, tenant: i64, table: &str) -> Result<usize> {
    let alias = ident("t")?;
    let select = Select {
        tenant: TenantId(tenant),
        from: TableRef {
            table: ident(table)?,
            alias: alias.clone(),
        },
        columns: vec![Col {
            alias,
            column: ident("id")?,
        }],
        filter: Cond::True,
        order: Vec::new(),
        limit: None,
        offset: None,
    };
    Ok(db.select(&select).await?.len())
}

/// Row-level security filters `zn_app` by the tenant setting; composite keys stop cross-tenant links.
async fn check_isolation(t: &TestDb, owner: &Admin) -> Result {
    let db = t.db();
    let tx = db.begin(TenantId(1)).await?;
    // Every insert leaves `id` to the identity sequence, so zn_app must be able to use it.
    let insert = |table: &str, columns: &[&str], row: Vec<Value>| -> Result<Insert> {
        Ok(Insert {
            tenant: TenantId(1),
            table: ident(table)?,
            alias: ident(table)?,
            columns: columns.iter().map(|c| ident(c)).collect::<Result<_>>()?,
            computed: Vec::new(),
            rows: vec![row.into_iter().map(Some).collect()],
            returning: vec![ident("id")?],
            money: Vec::new(),
        })
    };
    let returned_id = |rows: Vec<zn_sql::Row>| -> Result<i64> {
        match rows.as_slice() {
            [row] => match row.as_slice() {
                [Some(Value::Int(id))] => Ok(*id),
                other => Err(format!("unexpected id {other:?}").into()),
            },
            other => Err(format!("expected one row, got {}", other.len()).into()),
        }
    };
    let group = returned_id(
        tx.insert(&insert(
            "demo_group",
            &["name"],
            vec![Value::Text("done".into())],
        )?)
        .await?,
    )?;
    let kg = vec![Value::Text("kg".into())];
    let unit = returned_id(tx.insert(&insert("demo_unit", &["code"], kg)?).await?)?;
    let row = vec![Value::Int(group), Value::Int(unit)];
    let item = returned_id(
        tx.insert(&insert("demo_item", &["group", "unit"], row)?)
            .await?,
    )?;
    tx.insert(&insert(
        "demo_tag",
        &["name", "order"],
        vec![Value::Text("x".into()), Value::Int(1)],
    )?)
    .await?;
    tx.commit().await?;
    assert_eq!(ids(db, 1, "demo_group").await?, 1, "tenant 1 sees its row");
    assert_eq!(ids(db, 2, "demo_group").await?, 0, "tenant 2 sees nothing");
    assert_eq!(
        ids(db, 1, "demo_tag").await?,
        1,
        "the \"order\" column takes values"
    );

    // The policy alone, as zn_app without the compiled tenant predicate.
    let app = Admin::connect(t.app_url()).await?;
    expect(
        &app,
        "no tenant set, no rows",
        "SELECT count(*)::text FROM demo_group",
        "0",
    )
    .await?;
    let intruder = Admin::connect(t.app_url()).await?;
    let err = intruder
        .script(
            "BEGIN; SELECT set_config('zn.tenant_id', '1', true); \
             INSERT INTO demo_group (tenant_id, name) VALUES (2, 'x'); COMMIT",
        )
        .await
        .err()
        .ok_or("writing another tenant's row must fail")?;
    assert!(err.to_string().contains("row-level security"), "{err}");

    // As the owner (no RLS): a tenant-2 item (own unit) pointing at tenant 1's group cannot be stored.
    let err = owner
        .script(&format!(
            "WITH u AS (INSERT INTO demo_unit (tenant_id, code) VALUES (2, 'kg') RETURNING id) \
             INSERT INTO demo_item (tenant_id, \"group\", unit) SELECT 2, {group}, id FROM u"
        ))
        .await
        .err()
        .ok_or("a cross-tenant reference must fail")?;
    assert!(err.to_string().contains("demo_item__group__fk"), "{err}");

    // Deleting the group clears only the reference; the row keeps its tenant.
    owner
        .script(&format!("DELETE FROM demo_group WHERE id = {group}"))
        .await?;
    expect(
        owner,
        "SET NULL (group) keeps tenant_id",
        &format!(
            "SELECT tenant_id || ' ' || coalesce(\"group\"::text, 'null') FROM demo_item WHERE id = {item}"
        ),
        "1 null",
    )
    .await
}
