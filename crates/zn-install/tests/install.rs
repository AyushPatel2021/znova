//! Installing and upgrading against Postgres 18: a fresh install creates every table once for the
//! database and records the release and each tenant's modules; an upgrade adds a field and a model; a
//! vanished field is retired softly (its column and values stay); running the same target again
//! changes nothing.

mod common;

use common::{Result, Shop, T1, T2, database, dec, insert, int, rows, run, txt};
use zn_install::record;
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
