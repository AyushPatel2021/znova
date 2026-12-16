//! Installing and upgrading against Postgres 18: a fresh install creates every table once for the
//! database and records the release and each tenant's modules; an upgrade adds a field and a model; a
//! vanished field is retired softly (its column and values stay); running the same target again
//! changes nothing.

mod common;

use common::{Result, Shop, T1, T2, database, dec, insert, int, rows, run, txt};
use zn_install::release::{ModelId, PathIndexName};
use zn_install::{Module, record};
use zn_sql::admin::Admin;
use zn_sql::control::{Migrator, ReleasePhase};

async fn exists(owner: &Admin, relation: &str) -> Result<bool> {
    let check = format!(
        "DO $zn$ BEGIN IF to_regclass('{relation}') IS NULL THEN RAISE EXCEPTION 'missing'; END IF; END $zn$"
    );
    Ok(owner.script(&check).await.is_ok())
}

async fn column_exists(owner: &Admin, table: &str, column: &str) -> Result<bool> {
    let check = format!(
        "DO $zn$ BEGIN IF NOT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_name = '{table}' \
         AND column_name = '{column}') THEN RAISE EXCEPTION 'missing'; END IF; END $zn$"
    );
    Ok(owner.script(&check).await.is_ok())
}

#[tokio::test]
async fn a_fresh_install_creates_the_schema_once_and_records_every_tenant() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let modules = path.shop(Shop::V1)?;
    let outcome = run(&executor, &modules).await?;
    assert!(outcome.release.is_some());
    assert!(outcome.ran > 0);
    assert!(!outcome.dev);
    let owner = Admin::connect(t.owner_url()).await?;
    for table in [
        "people_user",
        "people_role",
        "shop_item",
        "shop_order",
        "shop_line",
    ] {
        assert!(exists(&owner, table).await?, "{table}");
    }
    assert_eq!(outcome.tenants.len(), 2);
    for report in &outcome.tenants {
        assert_eq!(report.modules, ["people", "shop"]);
        assert_eq!(report.removed, Vec::<String>::new());
    }
    let tx = t.db().begin(T2).await?;
    let installed = record::installed(&tx).await?;
    tx.rollback().await?;
    assert_eq!(installed.keys().collect::<Vec<_>>(), ["people", "shop"]);
    let shop = &installed["shop"];
    assert_eq!(shop.version, "1.0.0");
    assert_eq!(
        shop.logic_sha256.as_deref(),
        Some(zn_install::bundle::sha256_hex(common::LOGIC.as_bytes()).as_str())
    );
    assert_eq!(shop.manifest.module.name, "shop");

    let m = Migrator::connect(t.owner_url(), 2000).await?;
    let releases = m.latest_releases(5).await?;
    assert_eq!(releases.len(), 1);
    assert_eq!(releases[0].phase, ReleasePhase::Expanded);
    assert_eq!(releases[0].plan_sha256, outcome.plan_sha256);

    // The same target again: no plan, no release, nothing for the tenants.
    let again = run(&executor, &modules).await?;
    assert_eq!(again.release, None);
    assert_eq!(again.ran, 0);
    assert!(again.tenants.iter().all(|r| r.modules.is_empty()));
    assert_eq!(m.latest_releases(5).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn an_upgrade_adds_a_field_and_a_model_and_contracts_the_previous_release() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    run(&executor, &path.shop(Shop::V1)?).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    assert!(!exists(&owner, "shop_tag").await?);
    assert!(!column_exists(&owner, "shop_item", "note").await?);

    let outcome = run(&executor, &path.shop(Shop::V2)?).await?;
    assert!(exists(&owner, "shop_tag").await?);
    assert!(column_exists(&owner, "shop_item", "note").await?);
    assert!(exists(&owner, "shop_item__note__ix").await?);
    assert!(outcome.registry.model("shop:tag").is_some());
    assert_eq!(
        outcome.contracted,
        Some(1),
        "the first release's contract ran first"
    );
    for report in &outcome.tenants {
        assert_eq!(report.modules, ["shop"], "people did not change");
    }
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    let releases = m.latest_releases(5).await?;
    let phases: Vec<ReleasePhase> = releases.iter().map(|r| r.phase).collect();
    assert_eq!(phases, [ReleasePhase::Expanded, ReleasePhase::Contracted]);

    // New rows use the new field, as zn_app, in each tenant.
    insert(
        t.db(),
        T1,
        "shop_item",
        &["name", "note"],
        vec![vec![Some(txt("pen")), Some(txt("blue"))]],
    )
    .await?;
    let read = rows(t.db(), T1, "shop_item", &["name", "note"]).await?;
    assert_eq!(read, [vec![Some(txt("pen")), Some(txt("blue"))]]);
    assert_eq!(rows(t.db(), T2, "shop_item", &["name"]).await?.len(), 0);
    Ok(())
}

#[tokio::test]
async fn a_vanished_field_is_retired_and_keeps_its_values() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    run(&executor, &path.shop(Shop::V2)?).await?;
    insert(
        t.db(),
        T1,
        "shop_item",
        &["name", "note", "price", "qty"],
        vec![vec![
            Some(txt("cup")),
            Some(txt("keep me")),
            Some(dec("1.00")),
            Some(int(1)),
        ]],
    )
    .await?;
    let modules = path.shop(Shop::V3)?;
    assert!(
        modules[1].retired.fields.iter().any(|f| f.stable_id == 5),
        "the lockfile's retired field is read"
    );
    let outcome = run(&executor, &modules).await?;
    assert!(outcome.release.is_some());
    let item = outcome.registry.model("shop:item").ok_or("no item")?;
    assert!(item.field("note").is_none(), "gone from the registry");
    let owner = Admin::connect(t.owner_url()).await?;
    assert!(
        column_exists(&owner, "shop_item", "note").await?,
        "the column stays"
    );
    let kept = rows(t.db(), T1, "shop_item", &["note"]).await?;
    assert_eq!(kept, [vec![Some(txt("keep me"))]], "and so do its values");
    // The retirement is recorded with the release; the contract phase waits until asked for (no
    // older release running) or the next upgrade.
    assert!(outcome.state.retired_fields.iter().any(|f| f.field == 5));
    assert_eq!(outcome.contracted, Some(1), "the V2 release's contract");
    let contracted = executor
        .run(
            &modules,
            &[T1, T2],
            &zn_install::Options {
                contract: true,
                ..zn_install::Options::default()
            },
        )
        .await?;
    assert_eq!(contracted.contracted, outcome.release);
    assert_eq!(contracted.release, None, "nothing new to plan");
    let m = zn_sql::control::Migrator::connect(t.owner_url(), 2000).await?;
    assert!(
        m.latest_releases(5)
            .await?
            .iter()
            .all(|r| r.phase == ReleasePhase::Contracted)
    );
    // A soft drop keeps the column, its values and its index until an approved purge.
    assert!(column_exists(&owner, "shop_item", "note").await?);
    assert!(exists(&owner, "shop_item__note__ix").await?);
    Ok(())
}

// ── Indexes for declared paths (SQL-5) ──

/// `people` and `shop` at `version`, its items sorted by `price` when `sorted` (a declared path no
/// other index covers), loaded.
fn shop_sorted(path: &common::ModulePath, version: Shop, sorted: bool) -> Result<Vec<Module>> {
    let mut shop = common::shop(version);
    if sorted {
        shop["models"][0]["order"] = serde_json::json!([{"field": "price"}]);
    }
    path.write(&common::people(), None, Some(&common::empty_lock()))?;
    path.write(
        &shop,
        Some(common::LOGIC),
        Some(&common::shop_lock(version)),
    )?;
    path.load()
}

fn price_index() -> Vec<PathIndexName> {
    vec![PathIndexName {
        model: ModelId {
            module: "shop".into(),
            model: 1,
        },
        column: "price".into(),
    }]
}

#[tokio::test]
async fn a_declared_sort_gets_its_index_once_and_loses_it_when_it_goes() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let owner = Admin::connect(t.owner_url()).await?;
    let first = run(&executor, &shop_sorted(&path, Shop::V1, true)?).await?;
    assert!(exists(&owner, "shop_item__price__px").await?);
    assert_eq!(first.state.path_indexes, Some(price_index()));
    // Another target that keeps the sort plans nothing for it.
    let second = run(&executor, &shop_sorted(&path, Shop::V2, true)?).await?;
    assert!(second.release.is_some());
    assert!(
        !second
            .plan
            .steps
            .iter()
            .any(|s| s.reason.starts_with("declared path")),
        "{:?}",
        second.plan.steps
    );
    assert_eq!(second.state.path_indexes, Some(price_index()));
    // The sort goes: dropped by the contract, which runs when asked for.
    let modules = shop_sorted(&path, Shop::V3, false)?;
    let third = run(&executor, &modules).await?;
    assert_eq!(third.state.path_indexes, Some(vec![]));
    assert!(
        exists(&owner, "shop_item__price__px").await?,
        "until contract"
    );
    let options = zn_install::Options {
        contract: true,
        ..zn_install::Options::default()
    };
    executor.run(&modules, &[T1, T2], &options).await?;
    assert!(!exists(&owner, "shop_item__price__px").await?);
    Ok(())
}

#[tokio::test]
async fn a_release_recorded_before_path_indexes_contracts_and_then_gets_them() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let modules = shop_sorted(&path, Shop::V1, true)?;
    run(&executor, &modules).await?;
    // Make release 1 look recorded by a planner without path indexes: its state has no
    // `path_indexes`, its hash is that of a plan without them, and the index was never built.
    let target: Vec<_> = modules.iter().map(|m| m.manifest.clone()).collect();
    let before = zn_schema::plan(&zn_schema::PlanInput {
        installed: &[],
        catalog: &zn_engine::physical::Catalog::default(),
        target: &target,
        retired: &zn_install::source::retired(&modules),
        app_role: &common::app_role()?,
        path_indexes: None,
    })?;
    assert!(
        !before
            .steps
            .iter()
            .any(|s| s.reason.starts_with("declared path"))
    );
    let sha = zn_install::plan_sha256(&before);
    owner_script(
        &t,
        &format!(
            "DROP INDEX \"shop_item__price__px\"; UPDATE \"zn_schema_release\" SET \
             \"state\" = \"state\" - 'path_indexes', \"plan_sha256\" = '{sha}' WHERE \"id\" = 1"
        ),
    )
    .await?;
    let owner = Admin::connect(t.owner_url()).await?;
    assert!(!exists(&owner, "shop_item__price__px").await?);
    let next = run(&executor, &shop_sorted(&path, Shop::V2, true)?).await?;
    assert_eq!(
        next.contracted,
        Some(1),
        "planned again without them, same hash"
    );
    assert!(exists(&owner, "shop_item__price__px").await?, "built now");
    assert_eq!(next.state.path_indexes, Some(price_index()));
    Ok(())
}

async fn owner_script(t: &zn_testkit::TestDb, sql: &str) -> Result {
    Admin::connect(t.owner_url()).await?.script(sql).await?;
    Ok(())
}
