//! An older binary on a database a newer `zn` migrated (docs/decisions.md 5 "An older binary on a
//! newer database", #986), against Postgres 18: the ledger holds an id the executor's list does not.
//! The installed modules and the release before serve with nothing planned, written or moved; other
//! modules, a contract and a release the newer `zn` left part way are refused (`ZN-M114`); a
//! downgrade asked for expands and keeps the path indexes it does not know, so the newer `zn` comes
//! back without rebuilding them. The newer `zn` is the same executor without a list.

mod common;

use common::{Result, Shop, T1, T2, database, run};
use serde_json::json;
use zn_install::{Executor, InstallError, Module, NewerCause, Options, Outcome};
use zn_sql::admin::Admin;
use zn_sql::control::{Migrator, ReleasePhase};
use zn_testkit::TestDb;

const LATER: &str = "later-0001-x";

/// The newer `zn` and the older one on one database; [`by_newer`] makes the ledger newer.
async fn both() -> Result<(TestDb, Executor, Executor)> {
    let (t, newer) = database().await?;
    let mut known = zn_install::framework_migrations(&common::app_role()?)?;
    known.extend(common::listings()?);
    let known: Vec<&str> = known.iter().map(|m| m.id).collect();
    let older =
        Executor::new(t.owner_url(), common::app_role()?, t.db().clone()).with_framework(&known);
    Ok((t, newer, older))
}

async fn owner(t: &TestDb, sql: &str) -> Result {
    Ok(Admin::connect(t.owner_url()).await?.script(sql).await?)
}

/// Records a framework migration the older binary does not know.
async fn by_newer(t: &TestDb) -> Result {
    owner(
        t,
        &format!("INSERT INTO zn_migration (id) VALUES ('{LATER}')"),
    )
    .await
}

/// `people` and `shop` at `version`, its items sorted by `price` when `sorted`: a declared path, so
/// an index `shop_item__price__px`.
fn sorted(path: &common::ModulePath, version: Shop, sorted: bool) -> Result<Vec<Module>> {
    let mut shop = common::shop(version);
    if sorted {
        shop["models"][0]["order"] = json!([{"field": "price"}]);
    }
    path.write(&common::people(), None, Some(&common::empty_lock()))?;
    path.write(
        &shop,
        Some(common::LOGIC),
        Some(&common::shop_lock(version)),
    )?;
    path.load()
}

fn with(contract: bool, downgrade: bool) -> Options {
    Options {
        contract,
        downgrade,
        ..Options::default()
    }
}

async fn phases(t: &TestDb) -> Result<Vec<ReleasePhase>> {
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    let rows = m.latest_releases(10).await?;
    Ok(rows.iter().map(|r| r.phase).collect())
}

/// Fails unless `check` holds, read as the owner.
async fn holds(t: &TestDb, what: &str, check: &str) -> Result {
    let sql = format!("DO $zn$ BEGIN IF NOT ({check}) THEN RAISE EXCEPTION 'no'; END IF; END $zn$");
    owner(t, &sql)
        .await
        .map_err(|e| format!("{what}: {e}").into())
}

/// The cause of the refusal, which names the unknown id.
fn cause(ran: std::result::Result<Outcome, InstallError>) -> Result<NewerCause> {
    match ran {
        Err(InstallError::NewerFramework(newer)) => {
            assert_eq!(newer.ids, [LATER]);
            let e = InstallError::NewerFramework(newer.clone());
            assert_eq!(e.code(), "ZN-M114");
            assert!(e.to_string().starts_with("ZN-M114: "), "{e}");
            assert!(e.to_string().contains(LATER), "{e}");
            Ok(newer.cause)
        }
        other => Err(format!("expected ZN-M114, got {other:?}").into()),
    }
}

/// The run planned, recorded and moved nothing, and names the unknown id.
fn untouched(o: &Outcome, one_behind: bool) {
    assert!(o.older);
    assert_eq!(o.one_behind, one_behind);
    assert_eq!(o.newer, [LATER]);
    assert_eq!((o.release, o.contracted, o.ran), (None, None, 0));
    assert!(o.plan.steps.is_empty() && o.tenants.is_empty());
}

#[tokio::test]
async fn the_installed_target_plans_nothing_and_names_the_id() -> Result {
    let (t, newer, older) = both().await?;
    let path = common::ModulePath::new()?;
    // The newer planner made an index this binary's modules do not ask for: recorded and held.
    run(&newer, &sorted(&path, Shop::V1, true)?).await?;
    let v1 = sorted(&path, Shop::V1, true)?;
    let known = run(&older, &v1).await?;
    assert!(
        !known.older && known.newer.is_empty(),
        "nothing unknown yet"
    );
    // A run with nothing to do: the list costs no statement, and neither does the newer ledger.
    let (idle, for_idle) =
        zn_testkit::measure(Box::pin(older.run(&v1, &[T1, T2], &Options::default()))).await;
    idle?;
    by_newer(&t).await?;
    for downgrade in [false, true] {
        let options = with(false, downgrade);
        let (ran, sent) = zn_testkit::measure(Box::pin(older.run(&v1, &[T1, T2], &options))).await;
        untouched(&ran?, false);
        assert!(
            sent.statements <= for_idle.statements && sent.round_trips <= for_idle.round_trips,
            "{sent:?} against {for_idle:?}"
        );
    }
    // Also with every tenant asked for, and for one never moved: this binary moves none here.
    let all = Options {
        tenants: zn_install::Tenants::All,
        ..Options::default()
    };
    untouched(&older.run(&v1, &[T1, T2], &all).await?, false);
    let third = zn_sql::query::TenantId(3);
    untouched(&older.run(&v1, &[third], &Options::default()).await?, false);
    assert_eq!(phases(&t).await?.len(), 1);
    holds(
        &t,
        "the third tenant has no finished run",
        "NOT EXISTS (SELECT 1 FROM zn_tenant_sync WHERE tenant_id = 3)",
    )
    .await
}

#[tokio::test]
async fn the_release_before_serves_and_another_target_is_refused_and_nothing_changes() -> Result {
    let (t, newer, older) = both().await?;
    let path = common::ModulePath::new()?;
    run(&newer, &path.shop(Shop::V1)?).await?;
    by_newer(&t).await?;
    // A target the newer release does not have, without the flag.
    let refused = older
        .run(&path.shop(Shop::V2)?, &[T1, T2], &Options::default())
        .await;
    assert_eq!(cause(refused)?, NewerCause::Target);
    holds(&t, "nothing made", "to_regclass('shop_tag') IS NULL").await?;
    assert_eq!(phases(&t).await?.len(), 1);

    run(&newer, &path.shop(Shop::V2)?).await?;
    let v1 = path.shop(Shop::V1)?;
    let open = [ReleasePhase::Expanded, ReleasePhase::Contracted];
    for downgrade in [false, true] {
        let ran = older.run(&v1, &[T1, T2], &with(false, downgrade)).await?;
        untouched(&ran, true);
        assert_eq!(phases(&t).await?, open);
    }
    Ok(())
}

#[tokio::test]
async fn a_contract_is_refused_for_every_target() -> Result {
    let (t, newer, older) = both().await?;
    let path = common::ModulePath::new()?;
    run(&newer, &path.shop(Shop::V1)?).await?;
    run(&newer, &path.shop(Shop::V2)?).await?;
    by_newer(&t).await?;
    let open = [ReleasePhase::Expanded, ReleasePhase::Contracted];
    for version in [Shop::V1, Shop::V2, Shop::V3] {
        for downgrade in [false, true] {
            let modules = path.shop(version)?;
            let refused = older.run(&modules, &[T1, T2], &with(true, downgrade)).await;
            assert_eq!(cause(refused)?, NewerCause::Contract, "{version:?}");
            assert_eq!(phases(&t).await?, open, "{version:?}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_downgrade_never_contracts() -> Result {
    let (t, newer, older) = both().await?;
    let path = common::ModulePath::new()?;
    for version in [Shop::V1, Shop::V2, Shop::V3] {
        run(&newer, &path.shop(version)?).await?;
    }
    by_newer(&t).await?;
    let before = phases(&t).await?;
    assert_eq!(before[0], ReleasePhase::Expanded);
    let v1 = path.shop(Shop::V1)?;
    let refused = older.run(&v1, &[T1, T2], &with(false, true)).await;
    assert_eq!(cause(refused)?, NewerCause::ContractPending { release: 3 });
    assert_eq!(phases(&t).await?, before);
    // Once the newer zn contracted, it plans, expands and leaves its own release expanded.
    newer
        .run(&path.shop(Shop::V3)?, &[T1, T2], &with(true, false))
        .await?;
    let v1 = path.shop(Shop::V1)?;
    let down = older.run(&v1, &[T1, T2], &with(false, true)).await?;
    assert_eq!((down.release, down.contracted), (Some(4), None));
    assert!(!down.older);
    assert_eq!(down.newer, [LATER]);
    assert_eq!(down.tenants.len(), 2, "the tenants move with it");
    assert_eq!(phases(&t).await?[0], ReleasePhase::Expanded);
    Ok(())
}

/// The promise is for path indexes: the plain index of a field V1 does not have goes with V1's own
/// contract, and V2 builds that one again.
#[tokio::test]
async fn a_downgrade_keeps_unknown_path_indexes_and_the_newer_zn_comes_back_without_rebuilding()
-> Result {
    let (t, newer, older) = both().await?;
    let path = common::ModulePath::new()?;
    run(&newer, &sorted(&path, Shop::V1, false)?).await?;
    let first = newer
        .run(
            &sorted(&path, Shop::V2, true)?,
            &[T1, T2],
            &with(true, false),
        )
        .await?;
    let recorded = first.state.path_indexes.clone();
    assert!(recorded.as_ref().is_some_and(|p| p.len() == 1));
    owner(
        &t,
        "CREATE TABLE zn_t_before AS SELECT c.oid AS o, c.relfilenode AS f FROM pg_class c \
         WHERE c.oid = 'shop_item__price__px'::regclass",
    )
    .await?;
    let same = "EXISTS (SELECT 1 FROM pg_class c JOIN zn_t_before b ON b.o = c.oid \
                AND b.f = c.relfilenode WHERE c.relname = 'shop_item__price__px')";
    by_newer(&t).await?;

    let down = older
        .run(
            &sorted(&path, Shop::V1, false)?,
            &[T1, T2],
            &with(false, true),
        )
        .await?;
    assert_eq!(down.release, Some(3));
    assert_eq!(down.state.path_indexes, recorded, "still recorded");
    assert!(
        !down
            .plan
            .steps
            .iter()
            .any(|s| s.reason.starts_with("declared path")),
        "{:?}",
        down.plan.steps
    );
    holds(&t, "kept by the downgrade", same).await?;

    let back = run(&newer, &sorted(&path, Shop::V2, true)?).await?;
    assert_eq!((back.release, back.contracted), (Some(4), Some(3)));
    assert_eq!(back.state.path_indexes, recorded);
    holds(&t, "the same index after the newer zn came back", same).await?;
    holds(
        &t,
        "V2's own index is there again",
        "to_regclass('shop_item__note__ix') IS NOT NULL",
    )
    .await
}

#[tokio::test]
async fn a_release_the_newer_zn_left_part_way_is_never_finished_here() -> Result {
    let (t, newer, older) = both().await?;
    let path = common::ModulePath::new()?;
    run(&newer, &path.shop(Shop::V1)?).await?;
    // A table under the name of the index V2 builds last stops the newer run part way.
    owner(&t, "CREATE TABLE shop_item__note__ix (x int)").await?;
    let stopped = run(&newer, &path.shop(Shop::V2)?).await;
    assert!(
        matches!(stopped, Err(InstallError::Db { .. })),
        "{stopped:?}"
    );
    owner(&t, "DROP TABLE shop_item__note__ix").await?;
    by_newer(&t).await?;
    let part = [ReleasePhase::Expanding, ReleasePhase::Contracted];
    for downgrade in [false, true] {
        let options = with(false, downgrade);
        // The settled modules serve beside it; its own target and any other wait for the newer zn.
        let v1 = path.shop(Shop::V1)?;
        untouched(&older.run(&v1, &[T1, T2], &options).await?, false);
        for version in [Shop::V2, Shop::V3] {
            let refused = older.run(&path.shop(version)?, &[T1, T2], &options).await;
            let unfinished = NewerCause::Unfinished { release: 2 };
            assert_eq!(cause(refused)?, unfinished, "{version:?}");
        }
        assert_eq!(phases(&t).await?, part);
    }
    let finished = run(&newer, &path.shop(Shop::V2)?).await?;
    assert_eq!(finished.release, Some(2));
    Ok(())
}

#[tokio::test]
async fn a_newer_zn_stopped_on_the_same_modules_leaves_them_serving() -> Result {
    let (t, newer, older) = both().await?;
    let path = common::ModulePath::new()?;
    let v1 = path.shop(Shop::V1)?;
    run(&newer, &v1).await?;
    // The newer planner's own work on the same modules, recorded and stopped before its first step.
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.set_release_phase(1, ReleasePhase::Contracted).await?;
    let settled = m.latest_releases(1).await?;
    let id = m
        .insert_release(
            ReleasePhase::Expanding,
            &"0".repeat(64),
            settled[0].state.clone(),
        )
        .await?;
    assert_eq!(id, 2);
    by_newer(&t).await?;
    for downgrade in [false, true] {
        let ran = older.run(&v1, &[T1, T2], &with(false, downgrade)).await?;
        untouched(&ran, false);
    }
    assert_eq!(phases(&t).await?[0], ReleasePhase::Expanding);
    Ok(())
}

/// The case #986 was found by: the installed modules, and a path index a newer planner made for a
/// rule this one does not know. The older `zn` leaves the index and its record alone; without the
/// ledger's word the same planner drops it, which the last run shows.
#[tokio::test]
async fn the_installed_target_keeps_a_path_index_this_planner_does_not_know() -> Result {
    let (t, newer, older) = both().await?;
    let path = common::ModulePath::new()?;
    let first = newer
        .run(
            &sorted(&path, Shop::V1, true)?,
            &[T1, T2],
            &with(true, false),
        )
        .await?;
    let recorded = first.state.path_indexes.clone();
    assert!(recorded.as_ref().is_some_and(|p| p.len() == 1));
    // The order that asks for the index goes from the recorded manifests, so only the state lists it.
    let mut state = first.state;
    for module in &mut state.installed {
        for model in &mut module.models {
            model.order.clear();
        }
    }
    state.target = state.installed.clone().into();
    let json = state.to_json()?.to_string().replace('\'', "''");
    owner(
        &t,
        &format!("UPDATE zn_schema_release SET state = '{json}'::jsonb WHERE id = 1"),
    )
    .await?;
    by_newer(&t).await?;

    let v1 = sorted(&path, Shop::V1, false)?;
    let there = "to_regclass('shop_item__price__px') IS NOT NULL";
    for downgrade in [false, true] {
        let ran = older.run(&v1, &[T1, T2], &with(false, downgrade)).await?;
        untouched(&ran, false);
        assert_eq!(ran.state.path_indexes, recorded, "still recorded");
        holds(&t, "the index stays", there).await?;
    }
    assert_eq!(phases(&t).await?, [ReleasePhase::Contracted]);

    let blind = newer.run(&v1, &[T1, T2], &with(true, false)).await?;
    assert_eq!(blind.release, Some(2));
    holds(
        &t,
        "dropped where nothing says a newer zn migrated",
        "to_regclass('shop_item__price__px') IS NULL",
    )
    .await
}
