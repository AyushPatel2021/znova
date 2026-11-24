//! An upgrade whose expand phase fails part way leaves the ops before the failure applied and its
//! release `expanding`; only the same target may resume it (a changed target could bind to the
//! half-built objects, `ZN-M086`), and the resumed run skips every op already in place and finishes.
//! Another runner waits on the migration lock instead of applying the same plan twice.

mod common;

use std::time::Duration;

use common::{Result, Shop, database, run};
use zn_install::InstallError;
use zn_sql::admin::Admin;
use zn_sql::control::{Migrator, ReleasePhase};

#[tokio::test]
async fn a_failed_expand_resumes_where_it_stopped() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    run(&executor, &path.shop(Shop::V1)?).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    // A table holding the name of the index V2 builds last makes that one op fail.
    owner
        .script("CREATE TABLE shop_item__note__ix (x int)")
        .await?;
    let v2 = path.shop(Shop::V2)?;
    let failed = run(&executor, &v2).await;
    let step = match &failed {
        Err(InstallError::Db { step, error }) => {
            assert_eq!(error.sqlstate(), Some("42P07"), "{error}");
            step.clone()
        }
        other => panic!("expected ZN-M080, got {other:?}"),
    };
    assert!(step.contains("shop:item.note"), "{step}");
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    let phases: Vec<ReleasePhase> = m
        .latest_releases(5)
        .await?
        .iter()
        .map(|r| r.phase)
        .collect();
    assert_eq!(phases, [ReleasePhase::Expanding, ReleasePhase::Contracted]);
    // The ops before the failure are in place.
    owner
        .script("SELECT note FROM shop_item LIMIT 0; SELECT label FROM shop_tag LIMIT 0")
        .await?;

    owner.script("DROP TABLE shop_item__note__ix").await?;
    // Another target (V2 with one more field) may not run over the half-built V2.
    let mut changed = common::shop(Shop::V2);
    let extra = serde_json::json!({"name": "extra", "stable_id": 6, "label": "Extra",
                                   "help": "Extra", "type": {"kind": "int"}});
    changed["models"][0]["fields"]
        .as_array_mut()
        .ok_or("fields")?
        .push(extra);
    path.write(
        &changed,
        Some(common::LOGIC),
        Some(&common::shop_lock(Shop::V2)),
    )?;
    let refused = run(&executor, &path.load()?).await;
    match refused {
        Err(InstallError::Unfinished { release }) => assert_eq!(release, 2),
        other => panic!("expected ZN-M086, got {other:?}"),
    }
    // The settled release (V1) restarting meanwhile serves: it plans and touches nothing.
    let v1 = path.shop(Shop::V1)?;
    let serving = run(&executor, &v1).await?;
    assert!(serving.older);
    assert_eq!(
        (serving.release, serving.ran, serving.tenants.len()),
        (None, 0, 0)
    );
    let v2 = path.shop(Shop::V2)?;
    let outcome = run(&executor, &v2).await?;
    let planned = outcome
        .plan
        .steps
        .iter()
        .filter(|s| s.phase == zn_schema::Phase::Expand)
        .count();
    assert!(
        outcome.ran < planned,
        "ops in place were skipped: {} of {planned}",
        outcome.ran
    );
    assert!(outcome.release.is_some());
    owner
        .script("SELECT 1 FROM pg_index WHERE indexrelid = 'shop_item__note__ix'::regclass AND indisvalid")
        .await?;
    let phases: Vec<ReleasePhase> = m
        .latest_releases(5)
        .await?
        .iter()
        .map(|r| r.phase)
        .collect();
    assert_eq!(phases, [ReleasePhase::Expanded, ReleasePhase::Contracted]);
    Ok(())
}

#[tokio::test]
async fn concurrent_runs_apply_the_plan_once() -> Result {
    let (t, executor) = database().await?;
    let other = zn_install::Executor::new(t.owner_url(), common::app_role()?, t.db().clone());
    let path = common::ModulePath::new()?;
    let modules = path.shop(Shop::V1)?;
    let both = async { tokio::join!(run(&executor, &modules), run(&other, &modules)) };
    let (a, b) = tokio::time::timeout(std::time::Duration::from_secs(60), both)
        .await
        .map_err(|_| "the two runners deadlocked")?;
    let (a, b) = (a?, b?);
    let recorded = [a.release, b.release]
        .iter()
        .filter(|r| r.is_some())
        .count();
    assert_eq!(recorded, 1, "the second runner found the release in place");
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    assert_eq!(m.latest_releases(5).await?.len(), 1);
    Ok(())
}

/// Runs the executor for both tenants with `retry`, cut off after a minute.
async fn run_with(
    executor: &zn_install::Executor,
    modules: &[zn_install::Module],
    retry: zn_install::Retry,
) -> Result<std::result::Result<zn_install::Outcome, InstallError>> {
    let options = zn_install::Options {
        retry,
        ..zn_install::Options::default()
    };
    let ran = executor.run(modules, &[common::T1, common::T2], &options);
    Ok(tokio::time::timeout(Duration::from_secs(60), ran)
        .await
        .map_err(|_| "the run waited on the lock instead of timing out")?)
}

#[tokio::test]
async fn a_step_whose_table_is_busy_is_tried_again_until_the_lock_is_free() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    run(&executor, &path.shop(Shop::V1)?).await?;
    let v2 = path.shop(Shop::V2)?;
    // Another session holds the item table, so the step that adds `item.note` cannot get its lock.
    let holder = Admin::connect(t.owner_url()).await?;
    holder
        .script("BEGIN; LOCK TABLE shop_item IN ACCESS EXCLUSIVE MODE")
        .await?;
    let once = zn_install::Retry {
        attempts: 1,
        ..zn_install::Retry::DEFAULT
    };
    match run_with(&executor, &v2, once).await? {
        Err(InstallError::Db { step, error }) => {
            assert_eq!(error.sqlstate(), Some("55P03"), "{step}: {error}");
        }
        other => return Err(format!("expected a busy lock, got {other:?}").into()),
    }
    // With tries left, the step waits out the holder, which lets go after a few lock timeouts.
    let release = async {
        tokio::time::sleep(Duration::from_millis(
            u64::from(zn_install::LOCK_TIMEOUT_MS) * 2,
        ))
        .await;
        holder.script("COMMIT").await
    };
    let patient = zn_install::Retry {
        attempts: 30,
        first_delay: Duration::from_millis(50),
        max_delay: Duration::from_millis(200),
    };
    let (ran, released) = tokio::join!(run_with(&executor, &v2, patient), release);
    released?;
    let outcome = ran??;
    assert!(outcome.release.is_some(), "the upgrade finished");
    let owner = Admin::connect(t.owner_url()).await?;
    owner.script("SELECT note FROM shop_item LIMIT 0").await?;
    Ok(())
}
