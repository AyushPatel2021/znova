//! A release runs the steps it recorded (docs/decisions.md section 5 "The install executor", #985): a
//! pending contract and a stopped expand of a release another planner made finish as recorded,
//! where planning them again would strand them (`ZN-M079`, `ZN-M086`). A release without steps of its
//! own plan is planned again, with the path indexes it recorded and no other.

mod common;

use std::collections::BTreeSet;

use common::{Result, Shop, database, run};
use zn_install::release::State;
use zn_install::{Executor, InstallError, Module, Outcome};
use zn_schema::{Ids, PlanInput};
use zn_sql::admin::Admin;
use zn_sql::control::{Migrator, Release, ReleasePhase};
use zn_testkit::TestDb;

/// `people` and `shop` V2 changed by `edit`, loaded.
fn shop_edited(
    path: &common::ModulePath,
    edit: impl FnOnce(&mut serde_json::Value),
) -> Result<Vec<Module>> {
    let mut shop = common::shop(Shop::V2);
    edit(&mut shop);
    path.write(&common::people(), None, Some(&common::empty_lock()))?;
    path.write(
        &shop,
        Some(common::LOGIC),
        Some(&common::shop_lock(Shop::V2)),
    )?;
    path.load()
}

/// V2 with the index of `item.note` turned off: its contract drops `shop_item__note__ix`.
fn without_index(path: &common::ModulePath) -> Result<Vec<Module>> {
    shop_edited(path, |shop| {
        shop["module"]["version"] = "1.1.1".into();
        shop["models"][0]["fields"][4]["index"] = false.into();
    })
}

/// The newest release.
async fn newest(t: &TestDb) -> Result<Release> {
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    let newest = m.latest_releases(1).await?.into_iter().next();
    Ok(newest.ok_or("no release")?)
}

/// Changes the newest release's row as `set` says.
async fn edit_newest(t: &TestDb, set: &str) -> Result {
    Admin::connect(t.owner_url())
        .await?
        .script(&format!(
            "UPDATE zn_schema_release SET {set} \
             WHERE id = (SELECT max(id) FROM zn_schema_release)"
        ))
        .await?;
    Ok(())
}

/// Turns the newest release into one another planner made: the reason `from` of its steps reads
/// "worded otherwise", and its hash is that planner's, which this one cannot make again.
async fn by_another_planner(t: &TestDb, from: &str) -> Result {
    let before = newest(t).await?.steps.ok_or("no steps recorded")?;
    assert!(before.to_string().contains(from), "{before}");
    edit_newest(
        t,
        &format!(
            "plan_sha256 = 'another', steps = jsonb_set(replace(steps::text, '\"reason\": \"{from}\"', \
             '\"reason\": \"worded otherwise\"')::jsonb, '{{plan_sha256}}', '\"another\"')"
        ),
    )
    .await
}

async fn exists(t: &TestDb, relation: &str) -> Result<bool> {
    let owner = Admin::connect(t.owner_url()).await?;
    let probe = format!("SELECT '{relation}'::regclass");
    Ok(owner.script(&probe).await.is_ok())
}

/// A run to V2 from V1 that stops at the index of `item.note`, its last step but the comments'
/// place taken by a table; the table is dropped again, the release still `expanding`.
async fn stopped() -> Result<(TestDb, Executor, common::ModulePath, Vec<Module>)> {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    run(&executor, &path.shop(Shop::V1)?).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script("CREATE TABLE shop_item__note__ix (x int)")
        .await?;
    let v2 = path.shop(Shop::V2)?;
    let failed = run(&executor, &v2).await.err();
    assert_eq!(failed.map(|e| e.code()), Some("ZN-M080"));
    owner.script("DROP TABLE shop_item__note__ix").await?;
    assert_eq!(newest(&t).await?.phase, ReleasePhase::Expanding);
    Ok((t, executor, path, v2))
}

fn code(ran: std::result::Result<Outcome, InstallError>) -> Option<&'static str> {
    ran.err().map(|e| e.code())
}

#[tokio::test]
async fn a_pending_contract_runs_as_recorded() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    run(&executor, &path.shop(Shop::V2)?).await?;
    let off = run(&executor, &without_index(&path)?).await?;
    assert_eq!((off.release, off.contracted), (Some(2), Some(1)));
    by_another_planner(&t, "index turned off").await?;
    let recorded = newest(&t).await?.steps;

    // What `zn plan` shows: the steps as recorded.
    let pending = executor.installed_numbered().await?.pending;
    let pending = pending.ok_or("a pending contract")?;
    assert_eq!((pending.release, pending.again), (2, None));
    let notes: Vec<String> = pending.steps?.iter().map(zn_schema::Step::note).collect();
    assert_eq!(notes, ["contract R1 shop:item.note: worded otherwise"]);

    // Without them the release is stranded, and the refusal says the way out.
    edit_newest(&t, "steps = NULL").await?;
    let next = path.shop(Shop::V3)?;
    let refused = run(&executor, &next).await.err();
    assert_eq!(refused.as_ref().map(InstallError::code), Some("ZN-M079"));
    let text = refused.map_or_else(String::new, |e| e.to_string());
    assert!(
        text.contains("release 2") && text.contains("(it recorded no steps)"),
        "{text}"
    );
    assert!(
        text.contains("zn migrate --contract with the release of zn that recorded it"),
        "{text}"
    );
    let pending = executor.installed_numbered().await?.pending;
    let refused = pending.and_then(|p| p.steps.err());
    assert_eq!(refused.map(|e| e.to_string()), Some(text));

    // With them a new target runs them first.
    let steps = recorded.ok_or("steps")?.to_string().replace('\'', "''");
    edit_newest(&t, &format!("steps = '{steps}'::jsonb")).await?;
    assert!(exists(&t, "shop_item__note__ix").await?);
    let ran = run(&executor, &next).await?;
    assert_eq!((ran.contracted, ran.release), (Some(2), Some(3)));
    assert!(!exists(&t, "shop_item__note__ix").await?, "dropped");
    Ok(())
}

#[tokio::test]
async fn a_stopped_expand_finishes_as_recorded() -> Result {
    let (t, executor, path, v2) = stopped().await?;
    let recorded = newest(&t).await?;
    by_another_planner(&t, "new field").await?;

    // Lockfiles that retire another id are another target: refused, as for a plan made again.
    let mut lock = common::shop_lock(Shop::V2);
    lock["models"]["shop:item"]["retired_fields"] = serde_json::json!([{"name": "old", "id": 77}]);
    path.write(&common::shop(Shop::V2), Some(common::LOGIC), Some(&lock))?;
    assert_eq!(code(run(&executor, &path.load()?).await), Some("ZN-M086"));

    // Finished with its own steps, which came back from the database as they were planned.
    let done = run(&executor, &v2).await?;
    assert_eq!(done.release, Some(2));
    assert_eq!(done.plan_sha256, "another");
    let state = State::from_json(recorded.state)?;
    assert_eq!(done.state, state, "the state it recorded");
    let mut planned = plan(&State::default(), &path.shop(Shop::V1)?, None)?;
    let first = manifests(&path.shop(Shop::V1)?);
    let v1 = State::default().next(
        &first,
        first.clone(),
        &zn_schema::Retired::default(),
        &planned.catalog,
    );
    planned = plan(&v1, &v2, None)?;
    assert_eq!(zn_install::plan_sha256(&planned), recorded.plan_sha256);
    for step in &mut planned.steps {
        if step.reason == "new field" {
            step.reason = "worded otherwise".to_owned();
        }
    }
    assert_eq!(done.plan.steps, planned.steps);
    assert!(exists(&t, "shop_item__note__ix").await?);

    // And its contract, which a new target runs first, is right.
    let next = run(&executor, &without_index(&path)?).await?;
    assert_eq!((next.contracted, next.release), (Some(2), Some(3)));
    Ok(())
}

#[tokio::test]
async fn a_stopped_expand_of_another_planner_without_steps_is_refused() -> Result {
    let (t, executor, _path, v2) = stopped().await?;
    edit_newest(&t, "steps = NULL").await?;
    let sha = newest(&t).await?.plan_sha256;
    edit_newest(&t, "plan_sha256 = 'another'").await?;
    assert_eq!(code(run(&executor, &v2).await), Some("ZN-M086"));
    // Planned again to the hash it recorded, it finishes.
    edit_newest(&t, &format!("plan_sha256 = '{sha}'")).await?;
    let done = run(&executor, &v2).await?;
    assert_eq!((done.release, done.plan_sha256), (Some(2), sha));
    Ok(())
}

/// An older framework's binary that marks an expanding release writes another hash and leaves the
/// steps: they are of another plan, so none of them runs and the release is planned again.
#[tokio::test]
async fn an_older_binarys_mark_plans_again() -> Result {
    let (t, executor, _path, v2) = stopped().await?;
    edit_newest(
        &t,
        "steps = '{\"v\": 1, \"plan_sha256\": \"before the mark\", \"steps\": []}'::jsonb",
    )
    .await?;
    let done = run(&executor, &v2).await?;
    assert_eq!(done.release, Some(2));
    assert!(
        exists(&t, "shop_item__note__ix").await?,
        "every step of the plan made again ran, not the none recorded"
    );
    // Its steps stay as they were; the contract does not run them either.
    let pending = executor.installed_numbered().await?.pending;
    assert_eq!(
        pending.and_then(|p| p.again).as_deref(),
        Some("its steps are of another plan")
    );
    Ok(())
}

#[tokio::test]
async fn contracted_steps_are_cleared() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    run(&executor, &path.shop(Shop::V1)?).await?;
    let recorded = newest(&t).await?;
    let steps = recorded.steps.ok_or("steps")?;
    assert_eq!(steps["plan_sha256"], recorded.plan_sha256.as_str());
    // A column, not a key of the state: the release before still reads the state.
    assert_eq!(recorded.state.get("steps"), None);
    // Asked for on its own, and with the release's own contract.
    let contract = zn_install::Options {
        contract: true,
        ..zn_install::Options::default()
    };
    let tenants = [common::T1, common::T2];
    let v1 = path.shop(Shop::V1)?;
    let ran = executor.run(&v1, &tenants, &contract).await?;
    assert_eq!((ran.contracted, ran.release), (Some(1), None));
    assert_eq!(newest(&t).await?.steps, None);
    let v2 = path.shop(Shop::V2)?;
    let ran = executor.run(&v2, &tenants, &contract).await?;
    assert_eq!((ran.contracted, ran.release), (Some(2), Some(2)));
    assert_eq!(newest(&t).await?.steps, None);
    assert!(executor.installed_numbered().await?.pending.is_none());
    Ok(())
}

#[tokio::test]
async fn another_role_is_refused() -> Result {
    let (t, executor, _path, v2) = stopped().await?;
    let role = common::app_role()?;
    let role = role.ident().as_str();
    let swap = |from: &str, to: &str| {
        format!(
            "steps = replace(steps::text, '\"app_role\": \"{from}\"', \
             '\"app_role\": \"{to}\"')::jsonb"
        )
    };
    edit_newest(&t, &swap(role, "zn_other")).await?;
    assert_eq!(code(run(&executor, &v2).await), Some("ZN-M079"));
    assert_eq!(newest(&t).await?.phase, ReleasePhase::Expanding);
    edit_newest(&t, &swap("zn_other", role)).await?;
    let done = run(&executor, &v2).await?;
    assert_eq!(done.release, Some(2));
    // Its contract is refused the same way.
    edit_newest(&t, &swap(role, "zn_other")).await?;
    let pending = executor.installed_numbered().await?.pending;
    let refused = pending.and_then(|p| p.steps.err());
    assert_eq!(refused.map(|e| e.code()), Some("ZN-M079"));
    Ok(())
}

fn manifests(modules: &[Module]) -> Vec<zn_engine::manifest::Manifest> {
    modules.iter().map(|m| m.manifest.clone()).collect()
}

/// This framework's plan from `state` to `modules`.
fn plan(
    state: &State,
    modules: &[Module],
    path_indexes_recorded: Option<&BTreeSet<zn_schema::PathIndex>>,
) -> Result<zn_schema::Plan> {
    Ok(zn_schema::plan(&PlanInput {
        path_indexes: Some(&state.held_path_indexes()?),
        path_indexes_recorded,
        ..PlanInput::new(
            &state.installed,
            &state.catalog()?,
            &manifests(modules),
            &zn_install::source::retired(modules),
            &common::app_role()?,
        )
    })?)
}

/// A framework from before the path index of an order recorded the release: no steps, no such
/// index in its state, and the hash of its plan without it. Expanded, it is contracted by the next
/// run, which then builds the index; expanding, it is finished without it first.
#[tokio::test]
async fn a_release_without_steps_ignores_newer_path_indexes() -> Result {
    for phase in [ReleasePhase::Expanded, ReleasePhase::Expanding] {
        let (t, executor) = database().await?;
        let path = common::ModulePath::new()?;
        let v1 = run(&executor, &path.shop(Shop::V1)?).await?.state;
        let v2 = shop_edited(&path, |shop| {
            shop["models"][0]["order"] = serde_json::json!([{"field": "price"}]);
        })?;
        run(&executor, &v2).await?;
        let mut older = plan(&v1, &v2, None)?;
        let all = older.steps.len();
        older
            .steps
            .retain(|s| !s.reason.starts_with("declared path"));
        assert_eq!(older.steps.len() + 1, all, "the one path index");
        let sha = zn_install::plan_sha256(&older);
        edit_newest(
            &t,
            &format!(
                "phase = '{}', steps = NULL, plan_sha256 = '{sha}', \
                 state = jsonb_set(state, '{{path_indexes}}', '[]')",
                phase.as_str()
            ),
        )
        .await?;
        let owner = Admin::connect(t.owner_url()).await?;
        owner.script("DROP INDEX shop_item__price__px").await?;
        if phase == ReleasePhase::Expanding {
            let done = run(&executor, &v2).await?;
            assert_eq!((done.release, done.contracted), (Some(2), None));
            assert_eq!(done.state.path_indexes, Some(vec![]));
            assert!(!exists(&t, "shop_item__price__px").await?);
        }
        let next = run(&executor, &v2).await?;
        assert_eq!((next.contracted, next.release), (Some(2), Some(3)));
        assert!(exists(&t, "shop_item__price__px").await?, "built now");
        let again = run(&executor, &v2).await?;
        assert_eq!((again.release, again.ran), (None, 0));
    }
    Ok(())
}

// ── `zn plan` and a run plan with one function | #1083 ──

/// What `zn plan` shows is what the next run records: the same hash, on a fresh database and over
/// an installed release.
#[tokio::test]
async fn the_shown_plan_is_the_one_the_run_records() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let role = common::app_role()?;
    for (shop, mut installed) in [
        (Shop::V1, Some(zn_install::Installed::nothing())),
        (Shop::V2, None),
    ] {
        let modules = path.shop(shop)?;
        let installed = match installed.take() {
            Some(nothing) => nothing,
            None => executor.installed_numbered().await?,
        };
        let retired = zn_install::source::retired(&modules);
        let shown = installed.plan(&manifests(&modules), &retired, &role)?;
        assert!(!shown.steps.is_empty());
        run(&executor, &modules).await?;
        assert_eq!(
            newest(&t).await?.plan_sha256,
            zn_install::plan_sha256(&shown)
        );
    }
    Ok(())
}
