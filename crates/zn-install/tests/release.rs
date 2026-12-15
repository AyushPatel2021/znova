//! An operator's release of a tenant's install hold (`Executor::release_hold`, `zn tenant release`;
//! docs/decisions.md section 5 "Releasing a hold"): a tenant held while a release is still to be
//! contracted refuses every new target (`ZN-M091`), so a fixed module could not reach it. After the
//! release the tenant is still held, so every channel (which reads the holds through
//! `zn_install::held`) still refuses it, but the next run with the fixed module moves it, contracts
//! the pending release first, and deletes the hold. The release writes its audit record in the same
//! transaction, refuses a tenant that is not held or already released (`ZN-M132`), runs only
//! between install runs (`ZN-M134`), and a run that holds the tenant again clears it. Rule 17: a release
//! sends exactly [`RELEASE`].
//!
//! The fixture's compute loops forever on a price of `99.99` (`common::LOGIC`).

mod common;

use common::{Result, Shop, T1, T2, database, dec, insert, int, rows, txt};
use zn_install::{ComputeDeadline, Hold, InstallError, Options, PageRows, Release};
use zn_sql::control::Migrator;
use zn_sql::query::{TenantId, Value};

/// One row per page and a compute deadline of 200 ms, as in `deadline.rs`.
fn paged() -> Result<Options> {
    Ok(Options {
        page_rows: PageRows::new(1)?,
        compute: ComputeDeadline::new(200)?,
        ..Options::default()
    })
}

/// `(tenant, code)` of each hold.
fn codes(holds: &[Hold]) -> Vec<(TenantId, &str)> {
    holds.iter().map(|h| (h.tenant, h.code.as_str())).collect()
}

/// `shop` at V2 with a bundle that no longer loops on `99.99`: the fixed module, a new target.
fn fixed(path: &common::ModulePath) -> Result<Vec<zn_install::Module>> {
    let slow = "    if (price[i] === \"99.99\") for (;;) {} // runs into the call's deadline\n";
    assert!(common::LOGIC.contains(slow), "the fixture's slow row");
    let bundle = common::LOGIC.replace(slow, "");
    let mut manifest = common::shop(Shop::V2);
    manifest["logic"]["sha256"] =
        serde_json::json!(zn_install::bundle::sha256_hex(bundle.as_bytes()));
    path.write(&manifest, Some(&bundle), Some(&common::shop_lock(Shop::V2)))?;
    path.load()
}

/// T1 held with `ZN-M130` by a run to V2 that left its release to contract (no `--contract`), T2
/// moved: the situation the release is for. Returns the module path and T1's item ids.
async fn held_with_a_release_pending(
    executor: &zn_install::Executor,
    db: &zn_sql::Db,
) -> Result<(common::ModulePath, Vec<i64>)> {
    let path = common::ModulePath::new()?;
    common::run(executor, &path.shop(Shop::V1)?).await?;
    let item = |price: &str| vec![Some(txt("thing")), Some(dec(price)), Some(int(1))];
    let ids = insert(
        db,
        T1,
        "shop_item",
        &["name", "price", "qty"],
        vec![item("99.99"), item("2.00")],
    )
    .await?;
    insert(
        db,
        T2,
        "shop_item",
        &["name", "price", "qty"],
        vec![item("5.00")],
    )
    .await?;
    let outcome = executor
        .run(&path.shop(Shop::V2)?, &[T1, T2], &paged()?)
        .await?;
    assert_eq!(codes(&outcome.held), [(T1, "ZN-M130")]);
    // V1's release was contracted first; V2's stays to contract.
    assert!(outcome.release.is_some() && outcome.contracted != outcome.release);
    Ok((path, ids))
}

fn release() -> Result<Release> {
    Ok(Release::new(
        "ops on test-host",
        "only the fixed module moves it",
    )?)
}

#[tokio::test]
async fn a_released_tenant_stays_refused_until_the_fixed_target_moves_it() -> Result {
    let (t, executor) = database().await?;
    let (path, ids) = held_with_a_release_pending(&executor, t.db()).await?;

    // Before the release: the fixed module is a new target, and the pending release cannot be
    // contracted while T1 is held.
    let refused = executor.run(&fixed(&path)?, &[T1, T2], &paged()?).await;
    let Err(InstallError::ContractHeld { tenants, .. }) = &refused else {
        panic!("expected ZN-M091: {refused:?}");
    };
    assert_eq!(tenants, &[T1.0]);
    let text = refused.err().map_or_default(|e| e.to_string());
    assert!(
        text.contains("release each hold first (zn tenant release <host> --reason <text>)"),
        "{text}"
    );
    // Every channel reads the holds through `held` (the server's start, the CLI, the jobs).
    assert_eq!(
        codes(&zn_install::held(t.db(), &[T1, T2]).await?),
        [(T1, "ZN-M130")]
    );

    // T2 is not held.
    let not_held = executor.release_hold(T2, &release()?).await.err();
    assert_eq!(
        not_held.as_ref().map(ToString::to_string).as_deref(),
        Some("ZN-M132: tenant 2 is not held: there is no hold to release")
    );

    // The release, counted (rule 17).
    let (released, counts) =
        zn_testkit::measure(Box::pin(executor.release_hold(T1, &release()?))).await;
    let released = released?;
    assert_eq!(counts, RELEASE, "{counts}");
    assert_eq!(released.hold.tenant, T1);
    assert_eq!(released.hold.code, "ZN-M130");
    assert!(
        released
            .hold
            .message
            .contains(&format!("shop:item row {}:", ids[0])),
        "{}",
        released.hold.message
    );

    audited(t.db(), &released).await?;

    // Still held, so still refused on every channel until a run moves it.
    assert_eq!(
        codes(&zn_install::held(t.db(), &[T1, T2]).await?),
        [(T1, "ZN-M130")]
    );
    // A second release is refused, naming the first.
    let again = executor.release_hold(T1, &release()?).await.err();
    let again = again.map_or_default(|e| e.to_string());
    assert!(
        again.starts_with(&format!(
            "ZN-M132: the hold of tenant 1 was already released by ops on test-host at {}",
            released.released_at
        )),
        "{again}"
    );

    // The fixed module now reaches T1: the pending release is contracted first, T1 recomputes from
    // its first row and its hold is deleted; T2 moves to the new target too.
    let moved = executor.run(&fixed(&path)?, &[T1, T2], &paged()?).await?;
    assert!(moved.contracted.is_some(), "the pending release contracted");
    assert!(moved.held.is_empty() && moved.holds.is_empty());
    let tenants: Vec<TenantId> = moved.tenants.iter().map(|r| r.tenant).collect();
    assert_eq!(tenants, [T1, T2]);
    assert_eq!(
        zn_install::held(t.db(), &[T1, T2]).await?,
        Vec::<Hold>::new()
    );
    let totals = rows(t.db(), T1, "shop_item", &["total"]).await?;
    assert_eq!(
        totals,
        [vec![Some(dec("199.98"))], vec![Some(dec("4.00"))]],
        "recomputed by the fixed module"
    );
    assert_eq!(
        rows(t.db(), T1, "zn_tenant_hold_release", &["id"])
            .await?
            .len(),
        1,
        "the audit record stays"
    );
    let gone = executor.release_hold(T1, &release()?).await.err();
    assert_eq!(
        gone.map(|e| e.code()),
        Some("ZN-M132"),
        "nothing to release"
    );
    Ok(())
}

#[tokio::test]
async fn a_release_refuses_to_wait_for_a_run_and_a_new_hold_clears_it() -> Result {
    let (t, executor) = database().await?;
    let (path, _) = held_with_a_release_pending(&executor, t.db()).await?;

    // An install run holds the migration lock: refused at once, nothing written.
    let run = Migrator::connect(t.owner_url(), 2000).await?;
    run.lock().await?;
    let busy = executor.release_hold(T1, &release()?).await.err();
    assert_eq!(
        busy.as_ref().map(ToString::to_string).as_deref(),
        Some(
            "ZN-M134: an install run (zn migrate, or a server's start) is under way, so the hold \
             of tenant 1 cannot be released now; release it once the run has ended"
        )
    );
    assert_eq!(
        rows(t.db(), T1, "zn_tenant_hold_release", &["id"]).await?,
        Vec::<Vec<Option<Value>>>::new()
    );
    run.unlock().await?;
    executor.release_hold(T1, &release()?).await?;

    // The same target again, the row still slow: T1 is held again for a new cause, so the release
    // no longer applies and the fixed module is refused again until another release.
    let again = executor
        .run(&path.shop(Shop::V2)?, &[T1, T2], &paged()?)
        .await?;
    assert_eq!(codes(&again.held), [(T1, "ZN-M130")]);
    let refused = executor.run(&fixed(&path)?, &[T1, T2], &paged()?).await;
    assert_eq!(refused.err().map(|e| e.code()), Some("ZN-M091"));
    let second = executor.release_hold(T1, &release()?).await?;
    assert_eq!(
        rows(t.db(), T1, "zn_tenant_hold_release", &["id"])
            .await?
            .len(),
        2,
        "one audit record per release"
    );
    assert_eq!(second.hold.code, "ZN-M130");
    let moved = executor.run(&fixed(&path)?, &[T1, T2], &paged()?).await?;
    assert_eq!(moved.holds, Vec::<Hold>::new());
    Ok(())
}

/// What a release sends (docs/decisions.md section 5 "Releasing a hold"): the data role's check,
/// the owner connection's lock tried and released, and the tenant's transaction: its `BEGIN` (two
/// statements with the tenant's setting, one round trip), the hold read and locked, its update, the
/// audit insert and the `COMMIT`: 9 statements in 8 round trips. Opening the owner connection
/// (its session settings) is connection setup, which the meter does not count, as for a run.
const RELEASE: zn_testkit::Counts = zn_testkit::Counts {
    statements: 9,
    syncs: 8,
    prepares: 0,
    round_trips: 8,
};

/// The audit record of `released`, written in the same transaction; T2 sees none of it (row-level
/// security).
async fn audited(db: &zn_sql::Db, released: &zn_install::Released) -> Result {
    let columns = [
        "id",
        "code",
        "message",
        "held_at",
        "reason",
        "released_by",
        "released_at",
    ];
    let audit = rows(db, T1, "zn_tenant_hold_release", &columns).await?;
    let [row] = audit.as_slice() else {
        panic!("one audit row: {audit:?}");
    };
    assert_eq!(row[0], Some(int(released.record)));
    assert_eq!(row[1], Some(txt("ZN-M130")));
    assert_eq!(row[2], Some(txt(&released.hold.message)));
    assert_eq!(row[3], Some(Value::Timestamp(released.held_at.clone())));
    assert_eq!(row[4], Some(txt("only the fixed module moves it")));
    assert_eq!(row[5], Some(txt("ops on test-host")));
    assert_eq!(row[6], Some(Value::Timestamp(released.released_at.clone())));
    assert_eq!(
        rows(db, T2, "zn_tenant_hold_release", &["id"]).await?,
        Vec::<Vec<Option<Value>>>::new()
    );
    Ok(())
}
