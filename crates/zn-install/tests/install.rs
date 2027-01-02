//! Installing and upgrading against Postgres 18: a fresh install creates every table once for the
//! database and records the release and each tenant's modules; an upgrade adds a field and a model; a
//! vanished field is retired softly (its column and values stay); running the same target again
//! changes nothing.

mod common;

use std::fmt::Write as _;

use common::{Result, Shop, T1, T2, database, dec, insert, int, rows, run, txt};
use zn_install::release::{ModelId, PathColumnName, PathIndexName};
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
    let column = |c: &str| PathColumnName {
        column: c.into(),
        desc: false,
        span: None,
    };
    vec![PathIndexName {
        model: ModelId {
            module: "shop".into(),
            model: 1,
        },
        columns: vec![column("price"), column("id")],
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
    recorded_before_path_indexes(&t, &modules).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    assert!(!exists(&owner, "shop_item__price__px").await?);
    // Built concurrently on a table that holds rows, in both tenants.
    priced(&t, &["1.00", "2.50", "2.50"]).await?;
    let next = run(&executor, &shop_sorted(&path, Shop::V2, true)?).await?;
    assert_eq!(
        next.contracted,
        Some(1),
        "planned again without them, same hash"
    );
    assert!(exists(&owner, "shop_item__price__px").await?, "built now");
    assert!(valid_px(&owner).await?);
    assert_eq!(next.state.path_indexes, Some(price_index()));
    assert_eq!(rows(t.db(), T1, "shop_item", &["price"]).await?.len(), 3);
    Ok(())
}

async fn owner_script(t: &zn_testkit::TestDb, sql: &str) -> Result {
    Admin::connect(t.owner_url()).await?.script(sql).await?;
    Ok(())
}

/// Three items per tenant at `prices`, as `zn_app`.
async fn priced(t: &zn_testkit::TestDb, prices: &[&str]) -> Result {
    for tenant in [T1, T2] {
        let all = prices
            .iter()
            .map(|p| vec![Some(txt("thing")), Some(dec(p)), Some(int(1))])
            .collect();
        insert(t.db(), tenant, "shop_item", &["name", "price", "qty"], all).await?;
    }
    Ok(())
}

/// Whether `shop_item__price__px` is a valid, non-unique `(tenant_id, price, id)` index.
async fn valid_px(owner: &Admin) -> Result<bool> {
    let check = "DO $zn$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_index i \
         WHERE i.indexrelid = to_regclass('shop_item__price__px') AND i.indisvalid \
         AND NOT i.indisunique AND i.indnatts = 3) THEN RAISE EXCEPTION 'not valid'; END IF; END $zn$";
    Ok(owner.script(check).await.is_ok())
}

/// Turns release 1 into one recorded before path indexes: no `path_indexes` in its state, the hash
/// of a plan without them, and the index never built.
async fn recorded_before_path_indexes(t: &zn_testkit::TestDb, modules: &[Module]) -> Result {
    let target: Vec<_> = modules.iter().map(|m| m.manifest.clone()).collect();
    let before = zn_schema::plan(&zn_schema::PlanInput {
        installed: &[],
        catalog: &zn_engine::physical::Catalog::default(),
        target: &target,
        retired: &zn_install::source::retired(modules),
        app_role: &common::app_role()?,
        path_indexes: None,
        path_indexes_recorded: None,
        older_files: false,
        numbered_held: true,
        ids: zn_schema::Ids::Held,
        keep_path_indexes: false,
    })?;
    assert!(
        !before
            .steps
            .iter()
            .any(|s| s.reason.starts_with("declared path"))
    );
    let sha = zn_install::plan_sha256(&before);
    owner_script(
        t,
        &format!(
            "DROP INDEX \"shop_item__price__px\"; UPDATE \"zn_schema_release\" SET \
             \"state\" = \"state\" - 'path_indexes', \"plan_sha256\" = '{sha}', \"steps\" = NULL \
             WHERE \"id\" = 1"
        ),
    )
    .await
}

#[tokio::test]
async fn an_unchanged_target_on_a_database_from_before_gets_them_once() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let modules = shop_sorted(&path, Shop::V1, true)?;
    run(&executor, &modules).await?;
    recorded_before_path_indexes(&t, &modules).await?;
    priced(&t, &["3.00", "1.00"]).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    assert!(!exists(&owner, "shop_item__price__px").await?);
    // The same target again: only the path index is new, and it is built.
    let same = run(&executor, &modules).await?;
    assert!(same.release.is_some(), "the index is a change of its own");
    assert!(valid_px(&owner).await?);
    assert_eq!(same.state.path_indexes, Some(price_index()));
    assert!(
        same.plan
            .steps
            .iter()
            .all(|s| s.reason.starts_with("declared path")),
        "{:?}",
        same.plan.steps
    );
    // And again: nothing to plan, record or send.
    let again = run(&executor, &modules).await?;
    assert_eq!((again.release, again.ran), (None, 0));
    assert_eq!(again.plan.steps, []);
    assert_eq!(again.state.path_indexes, Some(price_index()));
    Ok(())
}

#[tokio::test]
async fn an_interrupted_build_is_rebuilt_on_the_next_run() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    run(&executor, &shop_sorted(&path, Shop::V1, false)?).await?;
    priced(&t, &["2.00", "2.00"]).await?;
    // A build that died part way leaves an invalid index under the name: here a unique build
    // over equal prices fails after the catalog entry is made.
    let owner = Admin::connect(t.owner_url()).await?;
    let died = owner
        .script(
            "CREATE UNIQUE INDEX CONCURRENTLY \"shop_item__price__px\" ON \"shop_item\" \
             (\"tenant_id\", \"price\")",
        )
        .await;
    assert!(died.is_err(), "the equal prices fail the build");
    assert!(exists(&owner, "shop_item__price__px").await?, "left behind");
    assert!(!valid_px(&owner).await?);
    let next = run(&executor, &shop_sorted(&path, Shop::V2, true)?).await?;
    assert!(valid_px(&owner).await?, "dropped and built again");
    assert_eq!(next.state.path_indexes, Some(price_index()));
    Ok(())
}

#[tokio::test]
async fn a_release_an_older_framework_left_expanding_is_finished_without_them() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let v1 = shop_sorted(&path, Shop::V1, true)?;
    run(&executor, &v1).await?;
    recorded_before_path_indexes(&t, &v1).await?;
    // The older framework contracts release 1, records release 2 `expanding` toward V2 without
    // path indexes, and stops before its first step (a rolling deploy across this change).
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.set_release_phase(1, ReleasePhase::Contracted).await?;
    let settled = m.latest_releases(1).await?;
    let state = zn_install::release::State::from_json(settled[0].state.clone())?;
    assert_eq!(state.path_indexes, None);
    let v2 = shop_sorted(&path, Shop::V2, true)?;
    let target: Vec<_> = v2.iter().map(|m| m.manifest.clone()).collect();
    let retired = zn_install::source::retired(&v2);
    let older = zn_schema::plan(&zn_schema::PlanInput {
        installed: &state.installed,
        catalog: &state.catalog()?,
        target: &target,
        retired: &retired,
        app_role: &common::app_role()?,
        path_indexes: None,
        path_indexes_recorded: None,
        older_files: false,
        numbered_held: true,
        ids: zn_schema::Ids::Held,
        keep_path_indexes: false,
    })?;
    let mut recorded = state.next(&target, &retired, &older.catalog);
    recorded.path_indexes = None;
    let sha = zn_install::plan_sha256(&older);
    let id = m
        .insert_release(ReleasePhase::Expanding, &sha, recorded.to_json()?)
        .await?;
    assert_eq!(id, 2);
    // This framework finishes it as planned (no `ZN-M086`), still without path indexes.
    let finished = run(&executor, &v2).await?;
    assert_eq!(finished.release, Some(2));
    assert_eq!(finished.state.path_indexes, None);
    assert!(
        !finished
            .plan
            .steps
            .iter()
            .any(|s| s.reason.starts_with("declared path")),
        "{:?}",
        finished.plan.steps
    );
    let owner = Admin::connect(t.owner_url()).await?;
    assert!(!exists(&owner, "shop_item__price__px").await?);
    // The next run contracts it, planned again without them (same hash), and builds the index.
    let next = run(&executor, &v2).await?;
    assert_eq!((next.contracted, next.release), (Some(2), Some(3)));
    assert!(valid_px(&owner).await?);
    assert_eq!(next.state.path_indexes, Some(price_index()));
    // And then nothing is left to do.
    let again = run(&executor, &v2).await?;
    assert_eq!((again.release, again.ran), (None, 0));
    Ok(())
}

// ── An all-descending order of never-null terms is indexed as its ascending twin (SQL-14,
// docs/decisions.md section 3 "Tie-break and nulls of a descending order") ──

/// `people` and `shop` at `version`, its items in `order` (`name` is required), loaded.
fn shop_ordered(
    path: &common::ModulePath,
    version: Shop,
    order: serde_json::Value,
) -> Result<Vec<Module>> {
    let mut shop = common::shop(version);
    shop["models"][0]["order"] = order;
    path.write(&common::people(), None, Some(&common::empty_lock()))?;
    path.write(
        &shop,
        Some(common::LOGIC),
        Some(&common::shop_lock(version)),
    )?;
    path.load()
}

fn name_index(desc: bool) -> Vec<PathIndexName> {
    vec![PathIndexName {
        model: ModelId {
            module: "shop".into(),
            model: 1,
        },
        columns: vec![
            PathColumnName {
                column: "name".into(),
                desc,
                span: None,
            },
            PathColumnName {
                column: "id".into(),
                desc: false,
                span: None,
            },
        ],
    }]
}

#[tokio::test]
async fn a_held_descending_order_index_gives_way_to_its_twin() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let owner = Admin::connect(t.owner_url()).await?;
    // `name desc, id` holds what `name desc` was given before: `(tenant_id, name DESC NULLS LAST,
    // id)`.
    let before = serde_json::json!([{"field": "name", "desc": true}, {"field": "id"}]);
    let first = run(&executor, &shop_ordered(&path, Shop::V1, before)?).await?;
    assert!(exists(&owner, "shop_item__name__0desc__px").await?);
    assert_eq!(first.state.path_indexes, Some(name_index(true)));
    priced(&t, &["1.00", "2.50", "2.50"]).await?;
    // `name desc` now sorts `NULLS FIRST` with `id` descending: its index is `(tenant_id, name,
    // id)`, built concurrently in expand on a table holding rows, the old one kept until the
    // contract.
    let now = shop_ordered(
        &path,
        Shop::V2,
        serde_json::json!([{"field": "name", "desc": true}]),
    )?;
    let next = run(&executor, &now).await?;
    assert!(exists(&owner, "shop_item__name__px").await?, "built");
    assert!(
        exists(&owner, "shop_item__name__0desc__px").await?,
        "until contract"
    );
    assert_eq!(next.state.path_indexes, Some(name_index(false)));
    let built: Vec<_> = next
        .plan
        .steps
        .iter()
        .filter(|s| s.reason.starts_with("declared path"))
        .map(|s| (s.phase, s.risk, s.op.statements().concat()))
        .collect();
    assert_eq!(
        built,
        [(
            zn_schema::Phase::Expand,
            zn_schema::Risk::R1,
            "CREATE INDEX CONCURRENTLY IF NOT EXISTS \"shop_item__name__px\" ON \"shop_item\" \
             (\"tenant_id\", \"name\", \"id\")"
                .to_owned()
        )]
    );
    let options = zn_install::Options {
        contract: true,
        ..zn_install::Options::default()
    };
    executor.run(&now, &[T1, T2], &options).await?;
    assert!(!exists(&owner, "shop_item__name__0desc__px").await?);
    assert!(exists(&owner, "shop_item__name__px").await?);
    // And again: nothing to plan, record or send.
    let again = run(&executor, &now).await?;
    assert_eq!((again.release, again.ran), (None, 0));
    assert_eq!(again.plan.steps, []);
    assert_eq!(rows(t.db(), T1, "shop_item", &["name"]).await?.len(), 3);
    Ok(())
}

// ── Each module's audit record | AUDIT-1 part 2 (docs/decisions.md 7.7) ──

/// The installed manifests' digests of `tenant`, by module.
async fn digests(
    t: &zn_testkit::TestDb,
    tenant: zn_sql::query::TenantId,
) -> Result<std::collections::BTreeMap<String, String>> {
    let tx = t.db().begin(tenant).await?;
    let installed = record::installed(&tx).await?;
    tx.rollback().await?;
    Ok(installed
        .into_iter()
        .map(|(name, i)| (name, i.manifest_sha256))
        .collect())
}

/// Asserts `tenant`'s chain holds exactly `bodies`, in `seq` order, read by the owner (row-level
/// security does not apply to it); the statement fails unless every body is the expected one.
async fn bodies(owner: &Admin, tenant: zn_sql::query::TenantId, bodies: &[String]) -> Result {
    let mut checks = format!(
        "IF (SELECT count(*) FROM zn_audit WHERE tenant_id = {0}) <> {1} THEN \
         RAISE EXCEPTION 'tenant {0} holds another number of records'; END IF;",
        tenant.0,
        bodies.len()
    );
    for (i, body) in bodies.iter().enumerate() {
        let _ = write!(
            checks,
            " IF (SELECT convert_from(body, 'UTF8') FROM zn_audit WHERE tenant_id = {0} \
             AND seq = {1}) IS DISTINCT FROM '{2}' THEN RAISE EXCEPTION 'record {1} of tenant \
             {0} is another'; END IF;",
            tenant.0,
            i + 1,
            body.replace('\'', "''")
        );
    }
    owner
        .script(&format!("DO $$ BEGIN {checks} END $$"))
        .await?;
    Ok(())
}

fn module_body(module: &str, from: Option<&str>, to: Option<&str>, sha: Option<&str>) -> String {
    let text = |v: Option<&str>| v.map_or_else(|| "null".to_owned(), |v| format!("\"{v}\""));
    format!(
        "{{\"actor\":null,\"detail\":{{\"from\":{},\"manifest_sha256\":{},\"to\":{}}},\
         \"kind\":\"module.install\",\"subject\":\"{module}\",\"via\":\"install\"}}",
        text(from),
        text(sha),
        text(to)
    )
}

#[tokio::test]
async fn every_install_upgrade_and_removal_of_a_module_writes_its_record() -> Result {
    let (t, executor) = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let path = common::ModulePath::new()?;
    run(&executor, &path.shop(Shop::V1)?).await?;
    let first = digests(&t, T1).await?;
    run(&executor, &path.shop(Shop::V2)?).await?;
    let second = digests(&t, T1).await?;
    // The same target again writes nothing.
    run(&executor, &path.shop(Shop::V2)?).await?;
    let people_only: Vec<Module> = path
        .load()?
        .into_iter()
        .filter(|m| m.name() == "people")
        .collect();
    let explicit = zn_install::Options {
        downgrade: true,
        ..zn_install::Options::default()
    };
    executor.run(&people_only, &[T1, T2], &explicit).await?;
    let expected = [
        module_body("people", None, Some("1.0.0"), Some(&first["people"])),
        module_body("shop", None, Some("1.0.0"), Some(&first["shop"])),
        module_body("shop", Some("1.0.0"), Some("1.1.0"), Some(&second["shop"])),
        module_body("shop", Some("1.1.0"), None, None),
    ];
    for tenant in [T1, T2] {
        bodies(&owner, tenant, &expected).await?;
        let verified = zn_sql::audit::verify(
            t.db(),
            tenant,
            zn_sql::audit::VerifyPage::DEFAULT,
            zn_sql::audit::VerifyStatement::DEFAULT,
            zn_sql::audit::KEEP.from_vars(|_| None)?,
            None,
        )
        .await?;
        assert_eq!((verified.records, verified.broken), (4, None));
    }
    Ok(())
}

/// A module version too long for its `module.install` record is refused before the lock and any
/// DDL, so no tenant is left half installed: nothing is recorded, and the same modules at a
/// recordable version then install from nothing.
#[tokio::test]
async fn a_version_too_long_to_record_is_refused_before_any_ddl() -> Result {
    let (t, executor) = database().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let path = common::ModulePath::new()?;
    let mut shop = common::shop(Shop::V1);
    let long = format!("1.0.0-{}", "a".repeat(zn_sql::audit::MODULE_VERSION_MAX));
    shop["module"]["version"] = serde_json::json!(long);
    path.write(&common::people(), None, Some(&common::empty_lock()))?;
    path.write(
        &shop,
        Some(common::LOGIC),
        Some(&common::shop_lock(Shop::V1)),
    )?;
    let refused = run(&executor, &path.load()?).await.map_err(|e| e.code());
    assert_eq!(refused.err(), Some("ZN-A562"));
    for tenant in [T1, T2] {
        bodies(&owner, tenant, &[]).await?;
    }
    run(&executor, &path.shop(Shop::V1)?).await?;
    let first = digests(&t, T1).await?;
    bodies(
        &owner,
        T1,
        &[
            module_body("people", None, Some("1.0.0"), Some(&first["people"])),
            module_body("shop", None, Some("1.0.0"), Some(&first["shop"])),
        ],
    )
    .await
}

// ── held tenants outside a run | docs/decisions.md 5 "A hold holds back the contract" (#672) ──

/// The same target on a database from before path indexes, with release 1 still to contract: the
/// plan changes an index, so the run would contract release 1 first. With T1 held and so behind
/// (a held tenant has no finished target), a run for T2 alone plans nothing, run after run,
/// nothing applied; once the hold is released the run for T2 contracts release 1 and builds
/// the index (a released hold is not waited for), and T1 stays held.
#[tokio::test]
async fn a_run_for_some_tenants_never_contracts_past_a_tenant_held_outside_it() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let modules = shop_sorted(&path, Shop::V1, true)?;
    run(&executor, &modules).await?;
    recorded_before_path_indexes(&t, &modules).await?;
    insert(
        t.db(),
        T1,
        "zn_tenant_hold",
        &["code", "message"],
        vec![vec![
            Some(txt("ZN-M130")),
            Some(txt("ZN-M130: held by the test")),
        ]],
    )
    .await?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    // A held tenant never has a finished target.
    m.forget_synced(&[T1]).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let options = zn_install::Options::default();
    // T1 is behind release 1 too (no finished target), so a run of the installed target whose only
    // change is the index plans nothing on every run, instead of being refused before its walk
    // (docs/decisions.md 5 "No deadlock"). A run for both would walk T1 again (and here clear its
    // hold, its data being fine).
    for _ in 0..2 {
        let waits = executor.run(&modules, &[T2], &options).await?;
        assert_eq!(
            (waits.release, waits.contracted, waits.plan.steps.len()),
            (None, None, 0),
            "{waits:?}"
        );
        assert!(
            !exists(&owner, "shop_item__price__px").await?,
            "nothing applied"
        );
        let latest = m.latest_releases(1).await?;
        assert_eq!(
            latest.first().map(|r| (r.id, r.phase)),
            Some((1, ReleasePhase::Expanded))
        );
    }

    // Released: the run for T2 contracts release 1 and builds the index; T1 is still held.
    let release = zn_install::Release::new("ops on test-host", "fixed by hand")?;
    executor.release_hold(T1, &release).await?;
    let moved = executor.run(&modules, &[T2], &options).await?;
    assert_eq!(moved.contracted, Some(1));
    assert!(valid_px(&owner).await?);
    assert_eq!(moved.state.path_indexes, Some(price_index()));
    let held = zn_install::held(t.db(), &[T1, T2]).await?;
    assert_eq!(
        held.iter().map(|h| h.tenant).collect::<Vec<_>>(),
        [T1],
        "still refused until a run moves it"
    );
    Ok(())
}

// ── a run that changes only its own work waits for the tenants behind | #849 ──

/// A tenant created after release 1, never moved.
const T3: zn_sql::query::TenantId = zn_sql::query::TenantId(3);

/// The same target on a database from before path indexes, release 1 still to contract (as in
/// `an_unchanged_target_on_a_database_from_before_gets_them_once`), and T3 registered after it,
/// so behind it.
async fn behind_path_index() -> Result<(
    zn_testkit::TestDb,
    zn_install::Executor,
    common::ModulePath,
    Vec<Module>,
)> {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let modules = shop_sorted(&path, Shop::V1, true)?;
    run(&executor, &modules).await?;
    recorded_before_path_indexes(&t, &modules).await?;
    common::register(&Admin::connect(t.owner_url()).await?, &[T3]).await?;
    Ok((t, executor, path, modules))
}

/// Only the path index is new, so the run would contract release 1 first, which waits for T3: a
/// plain run for every tenant plans nothing (no release, no contract) and its walk moves T3; the
/// next run contracts release 1, records the index's release and builds it.
#[tokio::test]
async fn a_run_building_only_a_path_index_waits_for_a_tenant_behind_and_moves_it() -> Result {
    let (t, executor, _path, modules) = behind_path_index().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let all = [T1, T2, T3];
    let options = zn_install::Options::default();
    let waits = executor.run(&modules, &all, &options).await?;
    assert_eq!(
        (waits.release, waits.contracted, waits.plan.steps.len()),
        (None, None, 0),
        "{waits:?}"
    );
    let moved: Vec<_> = waits.tenants.iter().map(|r| r.tenant).collect();
    assert_eq!(moved, [T3], "T1 and T2 are up to date");
    assert!(!exists(&owner, "shop_item__price__px").await?);
    let next = executor.run(&modules, &all, &options).await?;
    assert_eq!(next.contracted, Some(1), "{next:?}");
    assert!(next.release.is_some());
    assert!(valid_px(&owner).await?);
    assert_eq!(next.state.path_indexes, Some(price_index()));
    Ok(())
}

/// In the same state, asked to contract: refused naming T3 (the installed target's own contract
/// asked for, not a new target's), nothing applied. A run for T1 and T2 plans nothing on every run,
/// since T3 is outside it; a run for T3 alone moves it, and the run for T1 and T2 then contracts
/// and builds.
#[tokio::test]
async fn while_a_tenant_is_behind_a_contract_is_refused_and_a_run_for_others_plans_nothing()
-> Result {
    let (t, executor, _path, modules) = behind_path_index().await?;
    let owner = Admin::connect(t.owner_url()).await?;
    let contract = zn_install::Options {
        contract: true,
        ..zn_install::Options::default()
    };
    let refused = executor.run(&modules, &[T1, T2, T3], &contract).await;
    assert!(
        matches!(&refused, Err(zn_install::InstallError::ContractBehind { release: 1, tenants, new_target: false }) if tenants == &[3]),
        "{refused:?}"
    );
    assert!(!exists(&owner, "shop_item__price__px").await?);
    for _ in 0..2 {
        let some = run(&executor, &modules).await?;
        assert_eq!(
            (some.release, some.contracted, some.plan.steps.len()),
            (None, None, 0),
            "{some:?}"
        );
    }
    assert!(!exists(&owner, "shop_item__price__px").await?);
    executor
        .run(&modules, &[T3], &zn_install::Options::default())
        .await?;
    let next = run(&executor, &modules).await?;
    assert_eq!(next.contracted, Some(1), "{next:?}");
    assert!(valid_px(&owner).await?);
    Ok(())
}

/// Rule 17: the wait costs the behind listing and the held tenants' listing (T3 is behind, under
/// no hold: no read per tenant), against the same run once nothing is behind and the target holds
/// nothing new; a hold on T3 adds the one read of its hold.
#[tokio::test]
async fn the_wait_for_a_tenant_behind_costs_two_listings_and_a_read_per_held_one() -> Result {
    let (t, executor, _path, modules) = behind_path_index().await?;
    let options = zn_install::Options::default();
    let measured = |tenants: &'static [zn_sql::query::TenantId]| {
        let executor = &executor;
        let modules = &modules;
        let options = &options;
        async move {
            let (done, sent) =
                zn_testkit::measure(Box::pin(executor.run(modules, tenants, options))).await;
            let done = done?;
            Result::<_>::Ok((done, sent))
        }
    };
    let (waits, waiting) = measured(&[T1, T2]).await?;
    assert_eq!((waits.release, waits.contracted), (None, None), "{waits:?}");
    insert(
        t.db(),
        T3,
        "zn_tenant_hold",
        &["code", "message"],
        vec![vec![
            Some(txt("ZN-M130")),
            Some(txt("ZN-M130: held by the test")),
        ]],
    )
    .await?;
    let (_, held) = measured(&[T1, T2]).await?;
    assert_eq!(
        (held.statements, held.round_trips),
        (waiting.statements + 1, waiting.round_trips + 1),
        "one read of T3's hold: {held:?} {waiting:?}"
    );
    // T3 moved (its run clears the hold, its data being fine), the index built: the same run
    // sends neither listing.
    executor.run(&modules, &[T3], &options).await?;
    let built = executor.run(&modules, &[T1, T2], &options).await?;
    assert!(built.release.is_some(), "{built:?}");
    let (idle, quiet) = measured(&[T1, T2]).await?;
    assert_eq!((idle.release, idle.contracted), (None, None), "{idle:?}");
    assert_eq!(
        (waiting.statements, waiting.round_trips),
        (quiet.statements + 2, quiet.round_trips + 2),
        "the behind and held listings: {waiting:?} {quiet:?}"
    );
    Ok(())
}
