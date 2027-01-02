//! What the executor refuses before anything is applied: a dev build on a database not flagged `dev`,
//! a bundle whose bytes differ from its manifest's hash or that lacks an export, and a plan above the
//! allowed risk without its approval. A refusal leaves no release and no tables behind.

mod common;

use common::{LOGIC, Result, Shop, T1, T2, database, people, run, shop, shop_lock};
use zn_install::{InstallError, Options};
use zn_schema::Risk;
use zn_sql::admin::Admin;
use zn_sql::control::{Migrator, ReleasePhase};

async fn releases(owner_url: &str) -> Result<usize> {
    let m = Migrator::connect(owner_url, 2000).await?;
    Ok(m.latest_releases(10).await?.len())
}

async fn has_table(owner_url: &str, table: &str) -> Result<bool> {
    let owner = Admin::connect(owner_url).await?;
    let check = format!(
        "DO $zn$ BEGIN IF to_regclass('{table}') IS NULL THEN RAISE EXCEPTION 'missing'; END IF; END $zn$"
    );
    Ok(owner.script(&check).await.is_ok())
}

#[tokio::test]
async fn a_dev_build_is_refused_until_the_database_is_flagged_dev() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let mut dev = shop(Shop::V1);
    dev["module"]["disabled"] = serde_json::json!(["logic/unused.ts"]);
    path.write(&people(), None, Some(&common::empty_lock()))?;
    path.write(&dev, Some(LOGIC), Some(&shop_lock(Shop::V1)))?;
    let modules = path.load()?;
    let refused = run(&executor, &modules).await;
    match refused {
        Err(InstallError::DevBuild { modules }) => assert_eq!(modules, ["shop"]),
        other => panic!("expected ZN-M070, got {other:?}"),
    }
    assert_eq!(releases(t.owner_url()).await?, 0);
    assert!(!has_table(t.owner_url(), "shop_item").await?);

    executor.mark_dev().await?;
    executor.mark_dev().await?;
    let outcome = run(&executor, &modules).await?;
    assert!(outcome.dev);
    assert!(outcome.release.is_some());
    assert!(has_table(t.owner_url(), "shop_item").await?);
    let (state, dev) = executor.installed().await?;
    assert!(dev);
    assert!(
        state.installed.iter().all(|m| m.module.disabled.is_empty()),
        "the record clears it"
    );
    Ok(())
}

#[tokio::test]
async fn a_bundle_that_differs_from_its_hash_is_refused() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    path.write(&people(), None, Some(&common::empty_lock()))?;
    let tampered = format!("{LOGIC}\nexport function extra() {{ return {{ cols: {{}} }}; }}\n");
    path.write(&shop(Shop::V1), Some(&tampered), Some(&shop_lock(Shop::V1)))?;
    let refused = run(&executor, &path.load()?).await;
    match &refused {
        Err(InstallError::BundleHash {
            module,
            expected,
            found,
        }) => {
            assert_eq!(module, "shop");
            assert_ne!(expected, found);
        }
        other => panic!("expected ZN-M073, got {other:?}"),
    }
    assert_eq!(refused.err().map(|e| e.code()), Some("ZN-M073"));
    assert_eq!(releases(t.owner_url()).await?, 0);
    assert!(!has_table(t.owner_url(), "people_user").await?);
    Ok(())
}

#[tokio::test]
async fn a_bundle_missing_an_export_or_failing_to_load_is_refused() -> Result {
    let (_t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    path.write(&people(), None, Some(&common::empty_lock()))?;
    let short = LOGIC.replace("export function itemDouble", "function itemDouble");
    let mut manifest = shop(Shop::V1);
    manifest["logic"]["sha256"] =
        serde_json::json!(zn_install::bundle::sha256_hex(short.as_bytes()));
    path.write(&manifest, Some(&short), Some(&shop_lock(Shop::V1)))?;
    match run(&executor, &path.load()?).await {
        Err(InstallError::BundleExports { missing, .. }) => assert_eq!(missing, ["itemDouble"]),
        other => panic!("expected ZN-M075, got {other:?}"),
    }
    let broken = format!("{LOGIC}\nconst at = new Date();\n");
    manifest["logic"]["sha256"] =
        serde_json::json!(zn_install::bundle::sha256_hex(broken.as_bytes()));
    path.write(&manifest, Some(&broken), None)?;
    let refused = run(&executor, &path.load()?).await;
    assert_eq!(
        refused.err().map(|e| e.code()),
        Some("ZN-M074"),
        "no Date in the runtime"
    );
    Ok(())
}

#[tokio::test]
async fn a_plan_above_the_allowed_risk_needs_its_approval() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    run(&executor, &path.shop(Shop::V1)?).await?;
    let v2 = path.shop(Shop::V2)?;
    let strict = Options {
        allowed: Risk::R0,
        ..Options::default()
    };
    let sha = match executor.run(&v2, &[T1, T2], &strict).await {
        Err(InstallError::Risk {
            risk,
            allowed,
            plan_sha256,
        }) => {
            assert_eq!(
                (risk, allowed),
                (Risk::R1, Risk::R0),
                "the index build scans rows"
            );
            plan_sha256
        }
        other => panic!("expected ZN-M071, got {other:?}"),
    };
    assert_eq!(releases(t.owner_url()).await?, 1);
    let wrong = Options {
        approved: Some("0".repeat(64)),
        ..strict.clone()
    };
    let refused = executor.run(&v2, &[T1, T2], &wrong).await;
    assert_eq!(refused.err().map(|e| e.code()), Some("ZN-M071"));
    let approved = Options {
        approved: Some(sha.clone()),
        ..strict
    };
    let outcome = executor.run(&v2, &[T1, T2], &approved).await?;
    assert_eq!(outcome.plan_sha256, sha);
    assert_eq!(outcome.plan.risk(), Risk::R1);
    assert_eq!(releases(t.owner_url()).await?, 2);
    Ok(())
}

#[tokio::test]
async fn dropping_or_lowering_modules_needs_an_explicit_downgrade() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    run(&executor, &path.shop(Shop::V1)?).await?;
    run(&executor, &path.shop(Shop::V2)?).await?;
    let people_only: Vec<zn_install::Module> = path
        .load()?
        .into_iter()
        .filter(|m| m.name() == "people")
        .collect();
    match run(&executor, &people_only).await {
        Err(InstallError::Removed { modules }) => assert_eq!(modules, ["shop"]),
        other => panic!("expected ZN-M084, got {other:?}"),
    }

    // The release before, starting while V2 is installed, plans and applies nothing.
    let v1 = path.shop(Shop::V1)?;
    let older = run(&executor, &v1).await?;
    assert!(older.older && older.one_behind);
    assert_eq!(older.newer, Vec::<String>::new());
    assert_eq!(
        (older.release, older.ran, older.tenants.len()),
        (None, 0, 0)
    );
    assert!(has_table(t.owner_url(), "shop_tag").await?);

    // Lowering one module while raising another is refused.
    let mut raised = people();
    raised["module"]["version"] = serde_json::json!("2.0.0");
    path.write(&raised, None, Some(&common::empty_lock()))?;
    let mixed = run(&executor, &path.load()?).await;
    match mixed {
        Err(InstallError::Downgrade { modules }) => assert_eq!(modules, ["shop"]),
        other => panic!("expected ZN-M085, got {other:?}"),
    }
    assert_eq!(releases(t.owner_url()).await?, 2);

    // Explicitly, a module may go: its tables stay, each tenant forgets it.
    path.write(&people(), None, Some(&common::empty_lock()))?;
    let explicit = Options {
        downgrade: true,
        ..Options::default()
    };
    let removed = executor.run(&people_only, &[T1, T2], &explicit).await?;
    assert!(removed.release.is_some());
    assert_eq!(removed.tenants[0].removed, ["shop"]);
    assert!(has_table(t.owner_url(), "shop_item").await?);
    Ok(())
}

#[tokio::test]
async fn a_module_found_twice_or_without_its_lockfile_is_refused() -> Result {
    let path = common::ModulePath::new()?;
    let other = common::ModulePath::new()?;
    path.write(&people(), None, Some(&common::empty_lock()))?;
    other.write(&people(), None, Some(&common::empty_lock()))?;
    let twice = zn_install::load_path(&[path.dir.clone(), other.dir.clone()]).err();
    assert_eq!(twice.map(|e| e.code()), Some("ZN-M076"));
    std::fs::remove_file(path.dir.join("people/schema.lock.json"))?;
    let unlocked = path.load().err().map(|e| e.to_string());
    assert!(
        unlocked
            .as_deref()
            .is_some_and(|e| e.starts_with("ZN-M082") && e.contains("missing")),
        "{unlocked:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_run_gives_up_with_a_code_while_another_session_holds_the_migration_lock() -> Result {
    use std::time::{Duration, Instant};
    use zn_sql::control::LockWait;
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    path.write(&people(), None, Some(&common::empty_lock()))?;
    path.write(&shop(Shop::V1), Some(LOGIC), Some(&shop_lock(Shop::V1)))?;
    let modules = path.load()?;
    let holder = Migrator::connect(t.owner_url(), 2000).await?;
    holder.lock().await?;
    let options = Options {
        lock_wait: LockWait::new(LockWait::MIN_MS)?,
        ..Options::default()
    };
    let started = Instant::now();
    let refused = executor.run(&modules, &[T1, T2], &options).await;
    // Lower bound only.
    assert!(started.elapsed() >= Duration::from_millis(LockWait::MIN_MS));
    match refused {
        Err(InstallError::Db { error, .. }) => assert_eq!(error.code(), "ZN-S395", "{error}"),
        other => panic!("expected ZN-S395, got {other:?}"),
    }
    assert_eq!(releases(t.owner_url()).await?, 0);
    holder.unlock().await?;
    assert!(run(&executor, &modules).await?.release.is_some());
    Ok(())
}

// ── the release before serves until the contract | #265 ──

/// The phases of the releases, newest first.
async fn phases(owner_url: &str) -> Result<Vec<ReleasePhase>> {
    let m = Migrator::connect(owner_url, 2000).await?;
    let rows = m.latest_releases(10).await?;
    Ok(rows.iter().map(|r| r.phase).collect())
}

fn explicit() -> Options {
    Options {
        downgrade: true,
        ..Options::default()
    }
}

#[tokio::test]
async fn the_release_before_serves_with_or_without_the_flag_and_the_newer_one_comes_back() -> Result
{
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    run(&executor, &path.shop(Shop::V1)?).await?;
    run(&executor, &path.shop(Shop::V2)?).await?;
    let open = [ReleasePhase::Expanded, ReleasePhase::Contracted];
    let v1 = path.shop(Shop::V1)?;
    // A rollback never forces the contract of what it needs: the flag changes nothing here.
    for options in [Options::default(), explicit()] {
        let serving = executor.run(&v1, &[T1, T2], &options).await?;
        assert!(serving.older && serving.one_behind, "{options:?}");
        assert_eq!((serving.release, serving.contracted), (None, None));
        assert_eq!((serving.ran, serving.tenants.len()), (0, 0));
        assert_eq!(phases(t.owner_url()).await?, open);
    }
    // V2 deployed again finds itself installed; V3 plans and contracts V2 as ever.
    let again = run(&executor, &path.shop(Shop::V2)?).await?;
    assert!(!again.older && again.release.is_none());
    let next = run(&executor, &path.shop(Shop::V3)?).await?;
    assert_eq!((next.release, next.contracted), (Some(3), Some(2)));
    Ok(())
}

#[tokio::test]
async fn two_releases_behind_or_past_the_contract_is_refused() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let too_old = |ran: std::result::Result<zn_install::Outcome, InstallError>| match ran {
        Err(e @ InstallError::TooOld { .. }) => {
            assert_eq!(e.code(), "ZN-M085");
            assert!(e.to_string().contains("zn migrate --downgrade"), "{e}");
        }
        other => panic!("expected ZN-M085, got {other:?}"),
    };
    run(&executor, &path.shop(Shop::V1)?).await?;
    let contract = Options {
        contract: true,
        ..Options::default()
    };
    executor
        .run(&path.shop(Shop::V2)?, &[T1, T2], &contract)
        .await?;
    too_old(run(&executor, &path.shop(Shop::V1)?).await);
    run(&executor, &path.shop(Shop::V3)?).await?;
    too_old(run(&executor, &path.shop(Shop::V1)?).await);
    assert_eq!(releases(t.owner_url()).await?, 3, "nothing recorded");
    // Asked for, it plans, and V2 deployed again after it plans too: it is newer, not the release
    // before.
    let down = executor
        .run(&path.shop(Shop::V1)?, &[T1, T2], &explicit())
        .await?;
    assert_eq!((down.release, down.contracted), (Some(4), Some(3)));
    assert!(!down.older);
    let up = run(&executor, &path.shop(Shop::V2)?).await?;
    assert_eq!((up.release, up.contracted), (Some(5), Some(4)));
    assert!(has_table(t.owner_url(), "shop_tag").await?);
    Ok(())
}
