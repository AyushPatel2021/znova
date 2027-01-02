//! File fields as references through the executor (docs/decisions.md 7.8 "A file field is a
//! reference"): a release an older framework recorded with a `file` field in its empty `jsonb`
//! handle contracts as it was planned, the next release moves the handle to a reference once
//! (nothing rewritten, the rows kept), and a release such a framework left expanding is finished as
//! it planned it before the move.

mod common;

use common::{Result, Shop, T1, T2, database, int, rows, run, txt};
use serde_json::json;
use zn_install::Module;
use zn_install::release::State;
use zn_sql::admin::Admin;
use zn_sql::control::{Migrator, ReleasePhase};

/// `people` and `shop` at `version`, its items with the field `sheet` (stable id 6) of `kind`.
fn shop_with_sheet(path: &common::ModulePath, version: Shop, kind: &str) -> Result<Vec<Module>> {
    let mut shop = common::shop(version);
    shop["models"][0]["fields"]
        .as_array_mut()
        .ok_or("no item fields")?
        .push(
            json!({"name": "sheet", "stable_id": 6, "label": "Sheet", "help": "A data sheet",
                     "type": {"kind": kind}, "pii": false}),
        );
    path.write(&common::people(), None, Some(&common::empty_lock()))?;
    path.write(
        &shop,
        Some(common::LOGIC),
        Some(&common::shop_lock(version)),
    )?;
    path.load()
}

/// Fails with `label` unless `query` (one text value) yields `expected`, as the owner.
async fn expect(owner: &Admin, label: &str, query: &str, expected: &str) -> Result {
    let check = format!(
        "DO $zn$ DECLARE got text := ({query}); BEGIN IF got IS DISTINCT FROM $e${expected}$e$ THEN \
         RAISE EXCEPTION 'got: %', coalesce(got, 'NULL'); END IF; END $zn$"
    );
    owner
        .script(&check)
        .await
        .map_err(|e| format!("{label}: {e}").into())
}

/// The columns of `shop_item` named `sheet*`, with their types.
const SHEET_COLUMNS: &str = "SELECT string_agg(column_name || ' ' || data_type, ',' ORDER BY \
     column_name) FROM information_schema.columns WHERE table_name = 'shop_item' \
     AND column_name LIKE 'sheet%'";

/// Turns release 1 (installed with `sheet` as a `json` field) into one an older framework recorded
/// for `file`: its state names the field `file` and keeps the handle column `sheet`, and its hash
/// is that of the plan that framework made (the field as a handle).
async fn recorded_with_a_handle(t: &zn_testkit::TestDb, owner: &Admin, files: &[Module]) -> Result {
    let target: Vec<_> = files.iter().map(|m| m.manifest.clone()).collect();
    let before = zn_schema::plan(&zn_schema::PlanInput {
        installed: &[],
        catalog: &zn_engine::physical::Catalog::default(),
        target: &target,
        retired: &zn_install::source::retired(files),
        app_role: &common::app_role()?,
        path_indexes: Some(&std::collections::BTreeSet::new()),
        path_indexes_recorded: None,
        older_files: true,
        numbered_held: true,
        ids: zn_schema::Ids::Held,
        keep_path_indexes: false,
    })?;
    let sha = zn_install::plan_sha256(&before);
    owner
        .script(&format!(
            "UPDATE \"zn_schema_release\" SET \"state\" = \
             replace(\"state\"::text, '\"kind\": \"json\"', '\"kind\": \"file\"')::jsonb, \
             \"plan_sha256\" = '{sha}', \"steps\" = NULL WHERE \"id\" = 1"
        ))
        .await?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    let state = State::from_json(m.latest_releases(1).await?[0].state.clone())?;
    assert!(state.file_handles(), "{:?}", state.columns);
    Ok(())
}

/// Two items per tenant, as `zn_app`.
async fn items(t: &zn_testkit::TestDb) -> Result {
    for tenant in [T1, T2] {
        let all = (0..2)
            .map(|_| vec![Some(txt("thing")), Some(int(1))])
            .collect();
        common::insert(t.db(), tenant, "shop_item", &["name", "qty"], all).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_release_recorded_with_a_file_handle_moves_it_to_a_reference_once() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let owner = Admin::connect(t.owner_url()).await?;
    run(&executor, &shop_with_sheet(&path, Shop::V1, "json")?).await?;
    let files = shop_with_sheet(&path, Shop::V1, "file")?;
    recorded_with_a_handle(&t, &owner, &files).await?;
    items(&t).await?;
    owner
        .script("CREATE TABLE zn_t_before AS SELECT pg_relation_filenode('shop_item') AS node")
        .await?;

    // The same modules on this framework: release 1 contracts as planned (same hash, no
    // `ZN-M079`), and release 2 moves the handle.
    let moved = run(&executor, &files).await?;
    assert_eq!((moved.contracted, moved.release), (Some(1), Some(2)));
    assert!(!moved.state.file_handles());
    let sheet: Vec<&str> = moved
        .state
        .columns
        .iter()
        .filter(|c| c.field.module == "shop" && c.field.field == 6)
        .map(|c| c.column.as_str())
        .collect();
    assert_eq!(sheet, ["sheet__file"], "one column recorded for the field");
    expect(
        &owner,
        "the handle stays retired beside the reference",
        SHEET_COLUMNS,
        "sheet jsonb,sheet__file bigint",
    )
    .await?;
    expect(
        &owner,
        "the reference's key, validated",
        "SELECT string_agg(conname || ' ' || convalidated::text, ',') FROM pg_constraint \
         WHERE conrelid = 'shop_item'::regclass AND conname LIKE '%sheet%'",
        "shop_item__sheet__file__fk true",
    )
    .await?;
    expect(
        &owner,
        "nothing is rewritten",
        "SELECT (node = pg_relation_filenode('shop_item'))::text FROM zn_t_before",
        "true",
    )
    .await?;
    for tenant in [T1, T2] {
        assert_eq!(rows(t.db(), tenant, "shop_item", &["name"]).await?.len(), 2);
    }

    // And again: nothing to plan, record or send.
    let again = run(&executor, &files).await?;
    assert_eq!((again.release, again.ran), (None, 0));
    assert_eq!(again.plan.steps, []);
    Ok(())
}

#[tokio::test]
async fn a_release_an_older_framework_left_expanding_keeps_its_file_handle() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let owner = Admin::connect(t.owner_url()).await?;
    run(&executor, &shop_with_sheet(&path, Shop::V1, "json")?).await?;
    let v1 = shop_with_sheet(&path, Shop::V1, "file")?;
    recorded_with_a_handle(&t, &owner, &v1).await?;
    // The older framework contracts release 1, records release 2 `expanding` toward V2 with the
    // field still a handle, and stops before its first step (a rolling deploy across this change).
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.set_release_phase(1, ReleasePhase::Contracted).await?;
    let state = State::from_json(m.latest_releases(1).await?[0].state.clone())?;
    let v2 = shop_with_sheet(&path, Shop::V2, "file")?;
    let target: Vec<_> = v2.iter().map(|m| m.manifest.clone()).collect();
    let retired = zn_install::source::retired(&v2);
    let older = zn_schema::plan(&zn_schema::PlanInput {
        installed: &state.installed,
        catalog: &state.catalog()?,
        target: &target,
        retired: &retired,
        app_role: &common::app_role()?,
        path_indexes: Some(&std::collections::BTreeSet::new()),
        path_indexes_recorded: None,
        older_files: true,
        numbered_held: true,
        ids: zn_schema::Ids::Held,
        keep_path_indexes: false,
    })?;
    let recorded = state.next(&target, &retired, &older.catalog);
    assert!(recorded.file_handles());
    let sha = zn_install::plan_sha256(&older);
    let id = m
        .insert_release(ReleasePhase::Expanding, &sha, recorded.to_json()?)
        .await?;
    assert_eq!(id, 2);

    // This framework finishes it as planned (no `ZN-M086`): the handle stays a handle.
    let finished = run(&executor, &v2).await?;
    assert_eq!(finished.release, Some(2));
    assert!(finished.state.file_handles());
    expect(&owner, "still the handle", SHEET_COLUMNS, "sheet jsonb").await?;
    // The next run contracts it, planned again as it was (same hash), and moves the handle.
    let next = run(&executor, &v2).await?;
    assert_eq!((next.contracted, next.release), (Some(2), Some(3)));
    assert!(!next.state.file_handles());
    expect(
        &owner,
        "moved",
        SHEET_COLUMNS,
        "sheet jsonb,sheet__file bigint",
    )
    .await?;
    // And then nothing is left to do.
    let again = run(&executor, &v2).await?;
    assert_eq!((again.release, again.ran), (None, 0));
    Ok(())
}
