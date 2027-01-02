//! A numbered field installed before the planner built its unique index (docs/decisions.md 7.17
//! part 4, #573): the next run builds it once, and a field whose rows hold a number twice stops the
//! run with `ZN-H819`, the field and the count, never a value, and no index left behind.

mod common;

use std::fmt::Write as _;

use common::{Result, Shop, T1, T2, database, insert, run, txt};
use zn_install::Module;
use zn_sql::admin::Admin;
use zn_sql::control::{Migrator, ReleasePhase};
use zn_sql::query::TenantId;

const INDEX: &str = "shop_item__number__uq";

/// `people` and `shop` at `version` with `item.number` numbered (one series per tenant), loaded.
fn shop_numbered(path: &common::ModulePath, version: Shop) -> Result<Vec<Module>> {
    let mut shop = common::shop(version);
    let fields = shop["models"][0]["fields"]
        .as_array_mut()
        .ok_or("shop:item has fields")?;
    fields.push(serde_json::json!({
        "name": "number", "stable_id": 9, "label": "Number", "help": "Given at create",
        "type": {"kind": "string", "max": 32}, "readonly": true, "pii": false,
        "sequence": {"kind": "gapless", "format": "N{n:4}", "reset": "never", "scope": [],
            "date": null, "assign": "create", "start": 1}
    }));
    path.write(&common::people(), None, Some(&common::empty_lock()))?;
    path.write(
        &shop,
        Some(common::LOGIC),
        Some(&common::shop_lock(version)),
    )?;
    path.load()
}

/// The tenant table with tenants 1 to `n` (the count of repeated numbers pages through it). The
/// runs move tenants 1 and 2 only; the others stand for tenants every run moved, so their finished
/// targets never read as behind a release (#849).
async fn tenants(t: &zn_testkit::TestDb, n: u32) -> Result {
    // The table itself comes with the listings a fresh database applies (#849).
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    if !m
        .applied()
        .await?
        .iter()
        .any(|id| id == common::TENANT_MIGRATION)
    {
        m.apply(&zn_sql::ddl::FrameworkMigration {
            id: common::TENANT_MIGRATION,
            ops: zn_sql::control::tenant_tables(None)?,
        })
        .await?;
    }
    m.unlock().await?;
    Admin::connect(t.owner_url())
        .await?
        .script(&format!(
            "INSERT INTO zn_tenant (id, name) OVERRIDING SYSTEM VALUE SELECT i, 't' || i FROM generate_series(1, {n}) AS i \
             ON CONFLICT (id) DO NOTHING; \
             SELECT setval(pg_get_serial_sequence('zn_tenant', 'id'), \
             (SELECT max(id) FROM zn_tenant)); \
             INSERT INTO zn_tenant_sync (tenant_id, sync_sha256, synced_at) \
             SELECT i, 'moved', 'infinity' FROM generate_series(3, {n}) AS i"
        ))
        .await?;
    Ok(())
}

/// Turns the database into one a framework from before #573 installed: the numbered field's index
/// never built, and the newest release recorded as an older framework's.
async fn installed_before(t: &zn_testkit::TestDb) -> Result {
    Admin::connect(t.owner_url())
        .await?
        .script(&format!("DROP INDEX \"{INDEX}\""))
        .await?;
    recorded_before(t).await
}

/// The newest release recorded as an older framework's (`numbered_indexes` false, no steps).
async fn recorded_before(t: &zn_testkit::TestDb) -> Result {
    Admin::connect(t.owner_url())
        .await?
        .script(
            "UPDATE \"zn_schema_release\" SET \"numbered_indexes\" = false, \"steps\" = NULL \
             WHERE \"id\" = (SELECT max(\"id\") FROM \"zn_schema_release\")",
        )
        .await?;
    Ok(())
}

/// [`zn_sql::control::Release::numbered_indexes`] of the newest release.
async fn newest_numbered(t: &zn_testkit::TestDb) -> Result<bool> {
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    let newest = m.latest_releases(1).await?;
    Ok(newest.first().ok_or("a release")?.numbered_indexes)
}

/// Items of `tenant` with these numbers (`None`: unnumbered), as `zn_app`.
async fn numbered(t: &zn_testkit::TestDb, tenant: TenantId, numbers: &[Option<&str>]) -> Result {
    let rows = numbers
        .iter()
        .map(|n| vec![Some(txt("thing")), n.map(txt)])
        .collect();
    insert(t.db(), tenant, "shop_item", &["name", "number"], rows).await?;
    Ok(())
}

/// Whether the numbered field's index is there (`Some(valid)`) or not (`None`).
async fn index(owner: &Admin) -> Result<Option<bool>> {
    let probe = |valid: &str| {
        format!(
            "DO $zn$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_index i WHERE i.indexrelid = \
             to_regclass('{INDEX}') AND i.indisunique {valid}) THEN RAISE EXCEPTION 'no'; END IF; \
             END $zn$"
        )
    };
    if owner.script(&probe("")).await.is_err() {
        return Ok(None);
    }
    Ok(Some(owner.script(&probe("AND i.indisvalid")).await.is_ok()))
}

#[tokio::test]
async fn an_installed_numbered_field_without_its_index_gets_it_once() -> Result {
    let (t, executor) = database().await?;
    tenants(&t, 2).await?;
    let path = common::ModulePath::new()?;
    let modules = shop_numbered(&path, Shop::V1)?;
    run(&executor, &modules).await?;
    assert!(
        newest_numbered(&t).await?,
        "a fresh install records them built"
    );
    let owner = Admin::connect(t.owner_url()).await?;
    assert_eq!(index(&owner).await?, Some(true));
    installed_before(&t).await?;
    assert_eq!(index(&owner).await?, None);
    // Each tenant its own numbers, the same number in two tenants, and unnumbered rows.
    numbered(&t, T1, &[Some("N0001"), Some("N0002"), None, None]).await?;
    numbered(&t, T2, &[Some("N0001"), None]).await?;
    // The same target: only the index is planned, and it is built.
    let same = run(&executor, &modules).await?;
    assert!(same.release.is_some(), "the index is a change of its own");
    let reasons: Vec<(&str, &str)> = same
        .plan
        .steps
        .iter()
        .map(|s| (s.subject.as_str(), s.reason.as_str()))
        .collect();
    assert_eq!(
        reasons,
        [(
            "shop:item.number",
            "installed numbered field: its unique index where missing"
        )]
    );
    assert_eq!(index(&owner).await?, Some(true));
    assert!(newest_numbered(&t).await?);
    // It guards the numbers from now on.
    let taken = numbered(&t, T1, &[Some("N0002")]).await;
    assert!(taken.is_err(), "a number held already is refused");
    // And again: nothing to plan, record or send.
    let again = run(&executor, &modules).await?;
    assert_eq!((again.release, again.ran), (None, 0));
    assert_eq!(again.plan.steps, []);
    Ok(())
}

#[tokio::test]
async fn an_index_already_built_is_kept_and_the_release_records_it() -> Result {
    let (t, executor) = database().await?;
    tenants(&t, 1).await?;
    let path = common::ModulePath::new()?;
    let modules = shop_numbered(&path, Shop::V1)?;
    run(&executor, &modules).await?;
    // A release from before #573 over a database that holds the index (a field numbered under SQ1).
    recorded_before(&t).await?;
    let same = run(&executor, &modules).await?;
    assert!(same.release.is_some());
    assert_eq!(same.plan.steps.len(), 1, "{:?}", same.plan.steps);
    assert_eq!(same.ran, 0, "the index is in place, so the step is skipped");
    assert!(newest_numbered(&t).await?);
    let again = run(&executor, &modules).await?;
    assert_eq!((again.release, again.ran), (None, 0));
    Ok(())
}

#[tokio::test]
async fn numbers_held_twice_hold_their_tenants_while_the_rest_upgrade() -> Result {
    let (t, executor) = database().await?;
    // Past one page of tenants (500), so the count reads two.
    tenants(&t, 501).await?;
    let path = common::ModulePath::new()?;
    let modules = shop_numbered(&path, Shop::V1)?;
    run(&executor, &modules).await?;
    // The last tenant, outside every later run, finished release 1 in a run of its own (its row
    // the run's, not one made by hand), so whether it holds back a contract is the executor's.
    run_for(&executor, &modules, &[TenantId(501)]).await?;
    installed_before(&t).await?;
    // Two numbers twice in T1 (and unnumbered rows, which never clash), one three times in T2,
    // one twice in the last tenant: four numbers held more than once.
    numbered(
        &t,
        T1,
        &[
            Some("N0001"),
            Some("N0001"),
            Some("N0002"),
            Some("N0002"),
            None,
            None,
        ],
    )
    .await?;
    numbered(&t, T2, &[Some("N0005"), Some("N0005"), Some("N0005")]).await?;
    numbered(&t, TenantId(501), &[Some("N0009"), Some("N0009")]).await?;
    let capture = Capture::default();
    let first = run_captured(&executor, &modules, &capture).await?;
    // Each tenant whose numbers repeat is held with its own count, never a value; the release is
    // finished without the index, as an older framework's, so the other tenants upgrade.
    let expected = [(1, 2), (2, 1), (501, 1)];
    assert_eq!(held_counts(&first.held), expected, "{:?}", first.held);
    assert!(first.release.is_some(), "the release was finished");
    assert!(!newest_numbered(&t).await?, "recorded without the index");
    let owner = Admin::connect(t.owner_url()).await?;
    assert_eq!(index(&owner).await?, None, "the invalid index was dropped");
    for h in &first.held {
        assert!(
            !h.message.contains("N0"),
            "no value in a hold: {}",
            h.message
        );
    }
    // The run logged each tenant to fix with its count, one line each, and no value in any line.
    let lines = capture.lines();
    let tenants: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("hold numbers more than once"))
        .collect();
    assert_eq!(tenants.len(), 3, "{lines:#?}");
    for (line, (tenant, count)) in tenants.iter().zip(expected) {
        assert!(
            line.contains(&format!(
                "tenant={tenant} count={count} field=shop:item.number "
            )),
            "{line}"
        );
    }
    assert!(
        lines.iter().all(|l| !l.contains("N0")),
        "a number value in the log: {lines:#?}"
    );
    // Each held tenant holds the key no target has; the last one had finished the run's own
    // target, so it is stamped as up to date with release 2 (#849).
    synced(&t, &[1, 2, 501], HELD, 2, true).await?;
    // From the same per-tenant read the operator can run again.
    assert_eq!(
        repeated(&t).await?,
        expected,
        "the tenants whose numbers repeat, by id, each with its count"
    );
    // The next run counts the same repeats before the build: it holds the same tenants again,
    // records no release and tries no build, and the held tenants among the run's are visited but
    // stay held, their target not recorded.
    let releases = release_rows(&t).await?;
    let again = run(&executor, &modules).await?;
    assert_eq!(held_counts(&again.held), expected);
    assert_eq!(
        (again.release, again.ran, again.plan.steps.len()),
        (None, 0, 0)
    );
    assert_eq!(release_rows(&t).await?, releases, "no release row added");
    assert_eq!(again.tenants.len(), 0, "no held tenant moved");
    assert_eq!(held_counts(&again.holds), expected);
    // Once the numbers are their own, the next run builds the index, and the held tenants among
    // its own move and are released.
    owner
        .script(
            "DO $zn$ BEGIN \
             PERFORM set_config('zn.tenant_id', '1', true); \
             UPDATE shop_item SET number = 'N01' || id WHERE number IS NOT NULL; \
             PERFORM set_config('zn.tenant_id', '2', true); \
             UPDATE shop_item SET number = 'N02' || id WHERE number IS NOT NULL; \
             PERFORM set_config('zn.tenant_id', '501', true); \
             UPDATE shop_item SET number = 'N03' || id WHERE number IS NOT NULL; END $zn$",
        )
        .await?;
    assert!(repeated(&t).await?.is_empty(), "none left to fix");
    let built = run(&executor, &modules).await?;
    assert!(built.release.is_some());
    assert_eq!(built.contracted, Some(2), "no held tenant behind release 2");
    assert!(built.held.is_empty(), "{:?}", built.held);
    assert_eq!(index(&owner).await?, Some(true));
    assert!(newest_numbered(&t).await?);
    let moved: Vec<i64> = built.tenants.iter().map(|r| r.tenant.0).collect();
    assert_eq!(moved, [1, 2], "the run's held tenants moved");
    assert!(
        built.holds.is_empty(),
        "and were released: {:?}",
        built.holds
    );
    // Nothing left: the next run plans and moves nothing.
    let idle = run(&executor, &modules).await?;
    assert_eq!((idle.release, idle.ran), (None, 0));
    assert_eq!(idle.tenants.len(), 0, "nothing moved");
    Ok(())
}

/// Each hold's tenant and the count its text names, by tenant, checking every one is `ZN-H819`.
fn held_counts(holds: &[zn_install::Hold]) -> Vec<(i64, u64)> {
    let mut found: Vec<(i64, u64)> = holds
        .iter()
        .filter(|h| h.code == "ZN-H819")
        .filter_map(|h| {
            let count = h
                .message
                .split("hold ")
                .nth(1)?
                .split(' ')
                .next()?
                .parse()
                .ok()?;
            Some((h.tenant.0, count))
        })
        .collect();
    assert_eq!(found.len(), holds.len(), "{holds:?}");
    found.sort_unstable();
    found
}

#[tokio::test]
async fn a_release_an_older_framework_left_expanding_is_finished_without_them() -> Result {
    let (t, executor) = database().await?;
    tenants(&t, 1).await?;
    let path = common::ModulePath::new()?;
    let v1 = shop_numbered(&path, Shop::V1)?;
    run(&executor, &v1).await?;
    installed_before(&t).await?;
    // The older framework contracts release 1, records release 2 `expanding` toward V2 without
    // the index, and stops before its first step (a rolling deploy across this change).
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.set_release_phase(1, ReleasePhase::Contracted).await?;
    let settled = m.latest_releases(1).await?;
    let state = zn_install::release::State::from_json(settled[0].state.clone())?;
    let v2 = shop_numbered(&path, Shop::V2)?;
    let target: Vec<_> = v2.iter().map(|m| m.manifest.clone()).collect();
    let retired = zn_install::source::retired(&v2);
    let older = zn_schema::plan(&zn_schema::PlanInput {
        installed: &state.installed,
        catalog: &state.catalog()?,
        target: &target,
        retired: &retired,
        app_role: &common::app_role()?,
        path_indexes: Some(&state.held_path_indexes()?),
        path_indexes_recorded: None,
        older_files: false,
        numbered_held: true,
        ids: zn_schema::Ids::Held,
        keep_path_indexes: false,
    })?;
    let recorded = state.next(&target, &retired, &older.catalog);
    let sha = zn_install::plan_sha256(&older);
    let id = m
        .insert_release(ReleasePhase::Expanding, &sha, recorded.to_json()?)
        .await?;
    assert_eq!(id, 2);
    recorded_before(&t).await?;
    // This framework finishes it as planned (no `ZN-M086`), still without the index.
    let finished = run(&executor, &v2).await?;
    assert_eq!(finished.release, Some(2));
    let numbered_step = |o: &zn_install::Outcome| {
        o.plan
            .steps
            .iter()
            .any(|s| s.reason.starts_with("installed numbered field"))
    };
    assert!(!numbered_step(&finished), "{:?}", finished.plan.steps);
    let owner = Admin::connect(t.owner_url()).await?;
    assert_eq!(index(&owner).await?, None);
    assert!(
        !newest_numbered(&t).await?,
        "still the older framework's release"
    );
    // The next run contracts it, planned again without the index (same hash), and builds it.
    let next = run(&executor, &v2).await?;
    assert_eq!((next.contracted, next.release), (Some(2), Some(3)));
    assert!(numbered_step(&next));
    assert_eq!(index(&owner).await?, Some(true));
    assert!(newest_numbered(&t).await?);
    let again = run(&executor, &v2).await?;
    assert_eq!((again.release, again.ran), (None, 0));
    Ok(())
}

/// The tenants whose `shop:item.number` values repeat, each with how many numbers, as the run
/// counts them when the field's unique index cannot be built.
async fn repeated(t: &zn_testkit::TestDb) -> Result<Vec<(i64, u64)>> {
    let id = |s: &str| zn_sql::Ident::new(s);
    let index = zn_sql::ddl::PartialIndex {
        index: zn_sql::ddl::Index {
            name: id(INDEX)?,
            table: id("shop_item")?,
            columns: vec![id("tenant_id")?, id("number")?],
            unique: true,
            desc_nulls_last: vec![],
        },
        filter: zn_sql::ddl::IndexFilter::Numbered {
            column: id("number")?,
        },
    };
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    let limit = zn_sql::partition::StatementLimit::DEFAULT;
    Ok(m.numbered_duplicates(&index, limit).await?)
}

/// A tracing subscriber that keeps every event's fields as text (`name=value `), for the assertions
/// on what the run logged.
#[derive(Clone, Default)]
struct Capture(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl Capture {
    fn lines(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// Writes each field of an event as `name=value `.
struct Fields<'a>(&'a mut String);

impl tracing::field::Visit for Fields<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        // Writing to a String cannot fail.
        let _ = write!(self.0, "{}={value:?} ", field.name());
    }
}

impl tracing::Subscriber for Capture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut line = String::new();
        event.record(&mut Fields(&mut line));
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(line);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

// ── holds for repeated numbers: the other holds, the approval, a stop part way, the contract ──

/// Every release row, oldest first: id, phase, plan hash and whether it built the numbered indexes.
async fn release_rows(t: &zn_testkit::TestDb) -> Result<Vec<(i64, ReleasePhase, String, bool)>> {
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    let mut rows: Vec<_> = m
        .latest_releases(100)
        .await?
        .into_iter()
        .map(|r| (r.id, r.phase, r.plan_sha256, r.numbered_indexes))
        .collect();
    rows.reverse();
    Ok(rows)
}

/// Each hold of `tenants` as (tenant, code, text), in their order.
async fn holds_of(
    t: &zn_testkit::TestDb,
    tenants: &[TenantId],
) -> Result<Vec<(i64, String, String)>> {
    Ok(zn_install::held(t.db(), tenants)
        .await?
        .into_iter()
        .map(|h| (h.tenant.0, h.code, h.message))
        .collect())
}

/// A database where `shop:item.number` was installed before its index (release 1 recorded so and
/// contracted), T1 repeating two numbers and T2 one.
async fn repeating() -> Result<(zn_testkit::TestDb, zn_install::Executor, common::ModulePath)> {
    repeating_in(true).await
}

/// [`repeating`], T2 repeating only when `t2`.
async fn repeating_in(
    t2: bool,
) -> Result<(zn_testkit::TestDb, zn_install::Executor, common::ModulePath)> {
    let (t, executor) = database().await?;
    tenants(&t, 2).await?;
    let path = common::ModulePath::new()?;
    let modules = shop_numbered(&path, Shop::V1)?;
    run(&executor, &modules).await?;
    installed_before(&t).await?;
    Migrator::connect(t.owner_url(), 2000)
        .await?
        .set_release_phase(1, ReleasePhase::Contracted)
        .await?;
    numbered(&t, T1, &[Some("N0001"), Some("N0001"), Some("N0002")]).await?;
    numbered(&t, T1, &[Some("N0002")]).await?;
    let t2_numbers = if t2 {
        [Some("N0003"), Some("N0003")]
    } else {
        [Some("N0003"), Some("N0004")]
    };
    numbered(&t, T2, &t2_numbers).await?;
    Ok((t, executor, path))
}

fn contract() -> zn_install::Options {
    zn_install::Options {
        contract: true,
        ..zn_install::Options::default()
    }
}

#[tokio::test]
async fn a_tenant_held_for_another_reason_keeps_that_hold_and_the_contract_waits_for_it() -> Result
{
    let (t, executor, path) = repeating().await?;
    let modules = shop_numbered(&path, Shop::V1)?;
    // T1 held for its shipped data (an ordinary hold, not released), and outside this run.
    let ordinary = (1, "ZN-M090".to_owned(), "ZN-M090: refused".to_owned());
    insert(
        t.db(),
        T1,
        "zn_tenant_hold",
        &["code", "message"],
        vec![vec![Some(txt(&ordinary.1)), Some(txt(&ordinary.2))]],
    )
    .await?;
    let first = executor
        .run(&modules, &[T2], &zn_install::Options::default())
        .await?;
    // Both tenants repeat: T2 is held for it, T1 keeps the hold it had.
    assert_eq!(held_counts(&first.held), [(2, 1)]);
    assert_eq!(first.release, Some(2));
    let held = holds_of(&t, &[T1, T2]).await?;
    assert_eq!(held[0], ordinary, "the earlier hold is kept");
    assert_eq!(held[1].1, "ZN-H819");
    // With T1 among the run's, its hold still holds back the contract, asked for or not.
    let second = executor.run(&modules, &[T1, T2], &contract()).await?;
    assert_eq!((second.contracted, second.release), (None, None));
    // Its data moved, so its earlier hold ends, and it is held for its numbers instead.
    assert_eq!(held_counts(&second.held), [(1, 2), (2, 1)]);
    assert!(second.tenants.is_empty(), "{:?}", second.tenants);
    // Now only holds for repeated numbers are left, which never hold back the contract.
    let third = executor.run(&modules, &[T1, T2], &contract()).await?;
    assert_eq!((third.contracted, third.release), (Some(2), None));
    assert_eq!(held_counts(&third.held), [(1, 2), (2, 1)]);
    assert_eq!(
        release_rows(&t).await?.len(),
        2,
        "no release added while they repeat"
    );
    Ok(())
}

#[tokio::test]
async fn a_released_hold_is_held_again_for_repeated_numbers() -> Result {
    let (t, executor, path) = repeating().await?;
    let modules = shop_numbered(&path, Shop::V1)?;
    insert(
        t.db(),
        T2,
        "zn_tenant_hold",
        &["code", "message"],
        vec![vec![Some(txt("ZN-M090")), Some(txt("ZN-M090: refused"))]],
    )
    .await?;
    executor
        .release_hold(T2, &zn_install::Release::new("ops", "the fix moves it")?)
        .await?;
    let first = run(&executor, &modules).await?;
    assert_eq!(held_counts(&first.held), [(1, 2), (2, 1)]);
    assert_eq!(first.release, Some(2));
    Ok(())
}

#[tokio::test]
async fn an_approval_carries_over_to_the_plan_without_the_refused_builds_and_the_contract_runs()
-> Result {
    let (t, executor, path) = repeating().await?;
    // V2 adds an indexed field to the items: a plan above R0 with or without the numbered build.
    let v2 = shop_numbered(&path, Shop::V2)?;
    let strict = zn_install::Options {
        allowed: zn_schema::Risk::R0,
        ..contract()
    };
    let refused = executor.run(&v2, &[T1, T2], &strict).await.err();
    let Some(zn_install::InstallError::Risk { plan_sha256, .. }) = refused else {
        panic!("not ZN-M071: {refused:?}");
    };
    let approved = zn_install::Options {
        approved: Some(plan_sha256.clone()),
        ..strict
    };
    let done = executor.run(&v2, &[T1, T2], &approved).await?;
    assert!(
        done.plan.risk() > zn_schema::Risk::R0,
        "a plan above allowed"
    );
    assert_ne!(done.plan_sha256, plan_sha256, "the plan without the build");
    assert!(
        !done
            .plan
            .steps
            .iter()
            .any(|s| s.reason.starts_with("installed numbered field"))
    );
    assert_eq!(held_counts(&done.held), [(1, 2), (2, 1)]);
    // Held for repeated numbers only, so the contract asked for runs.
    assert_eq!((done.release, done.contracted), (Some(2), Some(2)));
    assert!(!newest_numbered(&t).await?);
    Ok(())
}

/// The steps the newest release recorded.
async fn newest_steps(t: &zn_testkit::TestDb) -> Result<serde_json::Value> {
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    let newest = m.latest_releases(1).await?;
    let steps = newest.first().and_then(|r| r.steps.clone());
    Ok(steps.ok_or("no steps recorded")?)
}

/// How many builds of a numbered field's unique index recorded `steps` hold.
fn numbered_builds(steps: &serde_json::Value) -> usize {
    let steps = steps["steps"].as_array().map_or(&[][..], Vec::as_slice);
    steps
        .iter()
        .filter(|s| s["op"]["kind"] == "create_partial_index")
        .count()
}

/// The release whose builds were refused records its steps without them, so the next contract
/// runs those; a new numbered field's build in the same release stays (#985).
#[tokio::test]
async fn a_refused_build_leaves_the_recorded_steps_and_a_new_fields_build_stays() -> Result {
    let (t, executor, path) = repeating().await?;
    let mut shop = common::shop(Shop::V2);
    let numbered = |name: &str, id: u32| {
        serde_json::json!({
            "name": name, "stable_id": id, "label": "Number", "help": "Given at create",
            "type": {"kind": "string", "max": 32}, "readonly": true, "pii": false,
            "sequence": {"kind": "gapless", "format": "N{n:4}", "reset": "never", "scope": [],
                "date": null, "assign": "create", "start": 1}
        })
    };
    let fields = shop["models"][0]["fields"].as_array_mut();
    fields
        .ok_or("fields")?
        .extend([numbered("number", 9), numbered("second", 10)]);
    path.write(
        &shop,
        Some(common::LOGIC),
        Some(&common::shop_lock(Shop::V2)),
    )?;
    let v2 = path.load()?;
    let done = run(&executor, &v2).await?;
    assert_eq!((done.release, done.contracted), (Some(2), None));
    assert_eq!(held_counts(&done.held), [(1, 2), (2, 1)]);
    let steps = newest_steps(&t).await?;
    assert_eq!(steps["plan_sha256"], serde_json::json!(done.plan_sha256));
    assert_eq!(numbered_builds(&steps), 1, "the new field's own");
    let owner = Admin::connect(t.owner_url()).await?;
    assert_eq!(index(&owner).await?, None);
    owner
        .script("SELECT 'shop_item__second__uq'::regclass")
        .await?;
    Ok(())
}

#[tokio::test]
async fn a_run_stopped_right_after_the_mark_ends_as_one_full_run() -> Result {
    let (full_t, full_executor, full_path) = repeating().await?;
    let modules = shop_numbered(&full_path, Shop::V1)?;
    let full = run(&full_executor, &modules).await?;
    assert_eq!(full.release, Some(2));

    let (t, executor, path) = repeating().await?;
    let modules = shop_numbered(&path, Shop::V1)?;
    // The finish of a release recorded without its numbered indexes fails once: the run stops
    // right after the holds and the mark.
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script(
            "CREATE FUNCTION t_stop() RETURNS trigger LANGUAGE plpgsql AS $zn$ BEGIN \
             RAISE EXCEPTION 'stopped'; END $zn$; \
             CREATE TRIGGER t_stop BEFORE UPDATE ON zn_schema_release FOR EACH ROW \
             WHEN (OLD.phase = 'expanding' AND NEW.phase <> 'expanding' \
             AND NOT NEW.numbered_indexes) EXECUTE FUNCTION t_stop()",
        )
        .await?;
    let stopped = run(&executor, &modules).await.err();
    assert_eq!(
        stopped.as_ref().map(zn_install::InstallError::code),
        Some("ZN-M080"),
        "{stopped:?}"
    );
    let marked = release_rows(&t).await?;
    let (id, phase, sha, built) = marked.last().cloned().ok_or("a release")?;
    assert_eq!((id, phase, built), (2, ReleasePhase::Expanding, false));
    // The mark again changes nothing and does not fail.
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    let steps = newest_steps(&t).await?;
    assert_eq!(steps["plan_sha256"], serde_json::json!(sha));
    assert_eq!(numbered_builds(&steps), 0, "marked with the steps it runs");
    let other = serde_json::json!({"v": 1});
    assert!(m.mark_release_older(id, &sha, other).await?);
    assert_eq!(newest_steps(&t).await?, steps);
    assert_eq!(release_rows(&t).await?, marked);
    owner
        .script("DROP TRIGGER t_stop ON zn_schema_release; DROP FUNCTION t_stop()")
        .await?;
    // The next run resumes it and ends where one full run ended.
    let resumed = run(&executor, &modules).await?;
    assert_eq!(resumed.release, Some(2));
    assert_eq!(release_rows(&t).await?, release_rows(&full_t).await?);
    assert_eq!(
        holds_of(&t, &[T1, T2]).await?,
        holds_of(&full_t, &[T1, T2]).await?
    );
    let full_owner = Admin::connect(full_t.owner_url()).await?;
    assert_eq!(index(&owner).await?, None);
    assert_eq!(index(&full_owner).await?, None);
    // And from there both go on alike.
    let (a, b) = (
        run(&executor, &modules).await?,
        run(&full_executor, &modules).await?,
    );
    assert_eq!(
        (a.release, a.ran, held_counts(&a.held)),
        (b.release, b.ran, held_counts(&b.held))
    );
    assert_eq!(release_rows(&t).await?, release_rows(&full_t).await?);
    Ok(())
}

#[tokio::test]
async fn a_count_that_fails_stops_the_run_with_the_field_and_no_tenant_held() -> Result {
    let (t, executor, path) = repeating().await?;
    let modules = shop_numbered(&path, Shop::V1)?;
    // The tenant table held by another session: the count after the refused build, which pages
    // through it, fails on its lock wait.
    let owner = Admin::connect(t.owner_url()).await?;
    let locker = Admin::connect(t.owner_url()).await?;
    locker
        .script("BEGIN; LOCK TABLE zn_tenant IN ACCESS EXCLUSIVE MODE")
        .await?;
    let stopped = run(&executor, &modules).await.err();
    assert_eq!(
        stopped,
        Some(zn_install::InstallError::NumberedDuplicates {
            field: "shop:item.number".to_owned(),
            count: None,
            tenants: vec![],
        })
    );
    assert_eq!(
        holds_of(&t, &[T1, T2]).await?,
        [],
        "no tenant known, none held"
    );
    let rows = release_rows(&t).await?;
    assert_eq!(
        rows.last().map(|r| (r.0, r.1, r.3)),
        Some((2, ReleasePhase::Expanding, true)),
        "the release stays expanding, as recorded"
    );
    assert_eq!(
        index(&owner).await?,
        None,
        "the index the build left was dropped"
    );
    // Once the count works, the next run resumes it and holds the tenants.
    locker.script("ROLLBACK").await?;
    let resumed = run(&executor, &modules).await?;
    assert_eq!(resumed.release, Some(2));
    assert_eq!(held_counts(&resumed.held), [(1, 2), (2, 1)]);
    Ok(())
}

/// Holds T1 for its shipped data (an ordinary hold, not released).
async fn ordinary_hold(t: &zn_testkit::TestDb) -> Result {
    insert(
        t.db(),
        T1,
        "zn_tenant_hold",
        &["code", "message"],
        vec![vec![Some(txt("ZN-M090")), Some(txt("ZN-M090: refused"))]],
    )
    .await?;
    Ok(())
}

/// Gives T1's items numbers of their own.
async fn fix_numbers(t: &zn_testkit::TestDb) -> Result {
    Admin::connect(t.owner_url())
        .await?
        .script(
            "DO $zn$ BEGIN PERFORM set_config('zn.tenant_id', '1', true); \
             UPDATE shop_item SET number = 'M' || id WHERE tenant_id = 1 AND number IS NOT NULL; \
             END $zn$",
        )
        .await?;
    Ok(())
}

#[tokio::test]
async fn one_repeating_tenant_under_an_ordinary_hold_never_blocks_the_runs_after() -> Result {
    let (t, executor, path) = repeating_in(false).await?;
    let modules = shop_numbered(&path, Shop::V1)?;
    ordinary_hold(&t).await?;
    // T1 alone repeats; outside this run it keeps its hold, and the release ends without the index.
    let first = executor
        .run(&modules, &[T2], &zn_install::Options::default())
        .await?;
    assert_eq!((first.release, first.held.len()), (Some(2), 0));
    assert_eq!(holds_of(&t, &[T1]).await?[0].1, "ZN-M090");
    // The next run is not refused for the hold (no ZN-M091): it builds nothing and records no
    // release, and T1's data moves, so it is held for its numbers instead.
    let second = run(&executor, &modules).await?;
    assert_eq!(
        (second.release, second.contracted, second.ran),
        (None, None, 0)
    );
    assert_eq!(held_counts(&second.held), [(1, 2)]);
    // Only a hold for repeated numbers is left: the contract runs, still no release added.
    let third = executor.run(&modules, &[T1, T2], &contract()).await?;
    assert_eq!((third.release, third.contracted), (None, Some(2)));
    assert_eq!(release_rows(&t).await?.len(), 2);
    // Fixed, the next run builds the index, and T1 moves and is released.
    fix_numbers(&t).await?;
    let built = run(&executor, &modules).await?;
    assert_eq!(built.release, Some(3));
    assert!(newest_numbered(&t).await?);
    assert_eq!(holds_of(&t, &[T1, T2]).await?, []);
    assert_eq!(
        built.tenants.iter().map(|r| r.tenant).collect::<Vec<_>>(),
        [T1]
    );
    Ok(())
}

#[tokio::test]
async fn numbers_fixed_while_the_tenant_keeps_its_ordinary_hold_let_it_move_then_build() -> Result {
    let (t, executor, path) = repeating_in(false).await?;
    let modules = shop_numbered(&path, Shop::V1)?;
    ordinary_hold(&t).await?;
    executor
        .run(&modules, &[T2], &zn_install::Options::default())
        .await?;
    fix_numbers(&t).await?;
    // Held for its shipped data, T1 moves first (no ZN-M091, no build), and is released.
    let moved = run(&executor, &modules).await?;
    assert_eq!((moved.release, moved.ran), (None, 0));
    assert_eq!(
        moved.tenants.iter().map(|r| r.tenant).collect::<Vec<_>>(),
        [T1]
    );
    assert_eq!(holds_of(&t, &[T1, T2]).await?, []);
    // With no tenant held, the next run builds the index.
    let built = run(&executor, &modules).await?;
    assert_eq!(built.release, Some(3));
    let owner = Admin::connect(t.owner_url()).await?;
    assert_eq!(index(&owner).await?, Some(true));
    Ok(())
}

#[tokio::test]
async fn a_run_stopped_between_two_holds_leaves_no_held_tenant_recorded_up_to_date() -> Result {
    let (t, executor, path) = repeating().await?;
    let modules = shop_numbered(&path, Shop::V1)?;
    // T2's hold cannot be written once: the run stops after T1's.
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script(
            "CREATE FUNCTION t_refuse() RETURNS trigger LANGUAGE plpgsql AS $zn$ BEGIN \
             RAISE EXCEPTION 'refused'; END $zn$; \
             CREATE TRIGGER t_refuse BEFORE INSERT ON zn_tenant_hold FOR EACH ROW \
             WHEN (NEW.tenant_id = 2) EXECUTE FUNCTION t_refuse()",
        )
        .await?;
    let stopped = run(&executor, &modules).await.err();
    assert_eq!(
        stopped.as_ref().map(zn_install::InstallError::code),
        Some("ZN-M080"),
        "{stopped:?}"
    );
    assert_eq!(holds_of(&t, &[T1, T2]).await?.len(), 1, "T1 held, T2 not");
    owner
        .script("DROP TRIGGER t_refuse ON zn_tenant_hold; DROP FUNCTION t_refuse()")
        .await?;
    let again = run(&executor, &modules).await?;
    assert_eq!(held_counts(&again.held), [(1, 2), (2, 1)]);
    // Once fixed, both move and are released: neither was left recorded as up to date.
    fix_numbers(&t).await?;
    Admin::connect(t.owner_url())
        .await?
        .script(
            "DO $zn$ BEGIN PERFORM set_config('zn.tenant_id', '2', true); \
             UPDATE shop_item SET number = 'M' || id WHERE tenant_id = 2 AND number IS NOT NULL; \
             END $zn$",
        )
        .await?;
    let built = run(&executor, &modules).await?;
    assert!(built.release.is_some());
    assert_eq!(
        built.tenants.iter().map(|r| r.tenant).collect::<Vec<_>>(),
        [T1, T2]
    );
    assert_eq!(holds_of(&t, &[T1, T2]).await?, []);
    Ok(())
}

#[tokio::test]
async fn a_run_for_a_new_tenant_waits_for_the_repeats_of_the_others() -> Result {
    let (t, executor, path) = repeating().await?;
    let modules = shop_numbered(&path, Shop::V1)?;
    let first = run(&executor, &modules).await?;
    assert_eq!(held_counts(&first.held), [(1, 2), (2, 1)]);
    let releases = release_rows(&t).await?;
    // A tenant created while T1 and T2 repeat: its run alone counts them too, so it records no
    // release, contracts nothing and tries no build.
    Admin::connect(t.owner_url())
        .await?
        .script("INSERT INTO zn_tenant (name) VALUES ('t3')")
        .await?;
    let created = executor
        .run(&modules, &[TenantId(3)], &zn_install::Options::default())
        .await?;
    assert_eq!(
        (created.release, created.contracted, created.ran),
        (None, None, 0)
    );
    assert_eq!(release_rows(&t).await?, releases, "no release row added");
    assert_eq!(
        created.tenants.iter().map(|r| r.tenant).collect::<Vec<_>>(),
        [TenantId(3)]
    );
    Ok(())
}

/// [`run`] with the run's log kept as text in `capture`: a current-thread test, so every event of
/// the run lands there. A second registration of the same subscriber stays alive with it: with one
/// scoped dispatcher only, tracing computes the interest of a callsite first reached on another
/// test's thread from that thread's default (none) and caches `never`, so an event of this run
/// would be lost whenever a test beside it reached its callsite first.
async fn run_captured(
    executor: &zn_install::Executor,
    modules: &[Module],
    capture: &Capture,
) -> std::result::Result<zn_install::Outcome, zn_install::InstallError> {
    let (dispatch, _second) = (
        tracing::Dispatch::new(capture.clone()),
        tracing::Dispatch::new(capture.clone()),
    );
    let _logging = tracing::dispatcher::set_default(&dispatch);
    run(executor, modules).await
}

// ── held tenants outside a run while the index is unbuilt, and after the contract | #655 ──

/// Creates the next tenant; its id.
async fn new_tenant(t: &zn_testkit::TestDb, id: i64) -> Result<TenantId> {
    Admin::connect(t.owner_url())
        .await?
        .script(&format!("INSERT INTO zn_tenant (name) VALUES ('t{id}')"))
        .await?;
    Ok(TenantId(id))
}

#[tokio::test]
async fn a_run_for_a_new_tenant_waits_for_a_held_tenant_outside_it_while_the_index_is_unbuilt()
-> Result {
    let (t, executor, path) = repeating_in(false).await?;
    let modules = shop_numbered(&path, Shop::V1)?;
    ordinary_hold(&t).await?;
    // T1 repeats and keeps its ordinary hold outside the run: release 2 ends without the index.
    let first = executor
        .run(&modules, &[T2], &zn_install::Options::default())
        .await?;
    assert_eq!(first.release, Some(2));
    let releases = release_rows(&t).await?;
    assert_eq!(releases.last().map(|r| r.1), Some(ReleasePhase::Expanded));
    // Each tenant created after it waits for T1 like a run for all of them: no contract past it,
    // no release row per create. Still so once T1's numbers are fixed: its hold holds back the
    // contract until its data moves.
    for id in 3..=5 {
        if id == 5 {
            fix_numbers(&t).await?;
        }
        let created = new_tenant(&t, id).await?;
        let done = executor
            .run(&modules, &[created], &zn_install::Options::default())
            .await?;
        assert_eq!(
            (done.release, done.contracted, done.ran),
            (None, None, 0),
            "tenant {id}"
        );
        assert_eq!(
            done.tenants.iter().map(|r| r.tenant).collect::<Vec<_>>(),
            [created]
        );
        assert_eq!(release_rows(&t).await?, releases, "tenant {id}");
        assert_eq!(holds_of(&t, &[T1]).await?[0].1, "ZN-M090", "tenant {id}");
    }
    Ok(())
}

#[tokio::test]
async fn a_tenant_held_after_the_contract_never_keeps_fixed_numbers_waiting_for_the_build() -> Result
{
    let (t, executor, path) = repeating().await?;
    let modules = shop_numbered(&path, Shop::V1)?;
    fix_numbers(&t).await?;
    // Only T2 repeats: held for it, and its hold lets the contract run.
    let first = run(&executor, &modules).await?;
    assert_eq!(
        (first.release, held_counts(&first.held)),
        (Some(2), vec![(2, 1)])
    );
    let second = executor.run(&modules, &[T1, T2], &contract()).await?;
    assert_eq!(second.contracted, Some(2));
    // T1 held for its shipped data after that, the cause never fixed; T2's numbers fixed.
    ordinary_hold(&t).await?;
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script(
            "DO $zn$ BEGIN PERFORM set_config('zn.tenant_id', '2', true); \
             UPDATE shop_item SET number = 'M' || id WHERE tenant_id = 2 AND number IS NOT NULL; \
             END $zn$",
        )
        .await?;
    // Release 2 is contracted, so T1's hold refuses nothing: the build runs and T2 is released.
    let built = run(&executor, &modules).await?;
    assert_eq!(built.release, Some(3));
    assert_eq!(index(&owner).await?, Some(true));
    assert_eq!(
        built.tenants.iter().map(|r| r.tenant).collect::<Vec<_>>(),
        [T2]
    );
    let held = holds_of(&t, &[T1, T2]).await?;
    assert_eq!(
        held.iter().map(|h| (h.0, h.1.as_str())).collect::<Vec<_>>(),
        [(1, "ZN-M090")]
    );
    Ok(())
}

// ── the held tenants outside a run read once | #672 ──

/// While the settled release did not build the numbered index, a run reads the tenants held outside
/// it for 7.17 part 4; one asked to contract reuses those reads (no second listing), so it sends
/// what the same run not asked to contract sends, and each further tenant held outside the run
/// costs one statement in one round trip (a select that sets the tenant itself). The runs are for
/// T3, already moved, so nothing else differs between them (the repeats' count grows with the
/// tenants, two round trips per page of them).
#[tokio::test]
async fn a_run_asked_to_contract_reuses_the_reads_of_the_tenants_held_outside_it() -> Result {
    let (t, executor, path) = repeating_in(false).await?;
    let modules = shop_numbered(&path, Shop::V1)?;
    ordinary_hold(&t).await?;
    let first = executor
        .run(&modules, &[T2], &zn_install::Options::default())
        .await?;
    assert_eq!(first.release, Some(2));
    let t3 = new_tenant(&t, 3).await?;
    executor
        .run(&modules, &[t3], &zn_install::Options::default())
        .await?;
    let measured = |options: zn_install::Options| {
        let executor = &executor;
        let modules = &modules;
        async move {
            let (done, sent) =
                zn_testkit::measure(Box::pin(executor.run(modules, &[t3], &options))).await;
            let done = done?;
            assert_eq!(
                (done.release, done.contracted, done.tenants.len()),
                (None, None, 0)
            );
            Result::<_>::Ok(sent)
        }
    };
    let quiet = measured(zn_install::Options::default()).await?;
    let asked = measured(contract()).await?;
    // No second listing of the holds; asked to contract, only the listing of the run's tenants with
    // a live delete job (one statement; docs/decisions.md 5 "The install waits for delete jobs").
    assert_eq!(
        (asked.statements, asked.syncs, asked.round_trips),
        (quiet.statements + 1, quiet.syncs + 1, quiet.round_trips + 1),
        "no second listing: {asked:?} {quiet:?}"
    );
    // The run's constant part, the repeats' count (the index waits) and the 7.17 reads: one listing
    // and one statement for T1; and the delete jobs' listing.
    zn_testkit::Budget {
        statements: 31,
        round_trips: 17,
    }
    .check("a run for T3 asked to contract, T1 held outside it", asked)?;
    // A further tenant held outside the run: one statement more.
    insert(
        t.db(),
        TenantId(50),
        "zn_tenant_hold",
        &["code", "message"],
        vec![vec![Some(txt("ZN-M090")), Some(txt("ZN-M090: refused"))]],
    )
    .await?;
    let more = measured(contract()).await?;
    assert_eq!(
        (more.statements, more.round_trips),
        (asked.statements + 1, asked.round_trips + 1),
        "{more:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_release_with_the_target_unchanged_lets_the_next_plain_run_contract_it() -> Result {
    let (t, executor) = database().await?;
    tenants(&t, 2).await?;
    let path = common::ModulePath::new()?;
    let v1 = shop_numbered(&path, Shop::V1)?;
    assert_eq!(run(&executor, &v1).await?.release, Some(1));
    installed_before(&t).await?;
    // The same target again: release 2 builds only the index (`changes_alone`), keeps the sync key
    // and so skips both tenants, which keep the rows they had from release 1.
    let same = run(&executor, &v1).await?;
    assert_eq!(same.release, Some(2));
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script(
            "DO $zn$ BEGIN IF (SELECT count(*) FROM zn_tenant_sync AS s, zn_schema_release AS r \
             WHERE r.id = 2 AND s.tenant_id IN (1, 2) AND s.synced_at < r.created_at \
             AND s.sync_sha256 = r.sync_sha256) <> 2 THEN \
             RAISE EXCEPTION 'both tenants hold release 2''s key in a row older than it'; \
             END IF; END $zn$",
        )
        .await?;
    // A new target, one plain run: release 2's contract runs first (no tenant is behind it, as
    // each holds its key), then release 3 is recorded (#849).
    let v2 = shop_numbered(&path, Shop::V2)?;
    let next = run(&executor, &v2).await?;
    assert_eq!((next.contracted, next.release), (Some(2), Some(3)));
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    let newest = m.latest_releases(2).await?;
    let phases: Vec<(i64, ReleasePhase)> = newest.iter().map(|r| (r.id, r.phase)).collect();
    assert_eq!(
        phases,
        [(3, ReleasePhase::Expanded), (2, ReleasePhase::Contracted)]
    );
    Ok(())
}

// ── a tenant held for its numbers is recorded, never forgotten | #849 ──

/// [`zn_sql::control::migrator::HELD_NUMBERS_KEY`].
const HELD: &str = zn_sql::control::migrator::HELD_NUMBERS_KEY;

/// Fails unless every one of `tenants` has a row of `zn_tenant_sync` holding `key`, written at or
/// after release `release` (`after`) or before it.
async fn synced(
    t: &zn_testkit::TestDb,
    tenants: &[i64],
    key: &str,
    release: i64,
    after: bool,
) -> Result {
    let ids = tenants
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let n = tenants.len();
    let cmp = if after { ">=" } else { "<" };
    Admin::connect(t.owner_url())
        .await?
        .script(&format!(
            "DO $zn$ BEGIN IF (SELECT count(*) FROM zn_tenant_sync AS s, zn_schema_release AS r \
             WHERE r.id = {release} AND s.tenant_id IN ({ids}) AND s.sync_sha256 = '{key}' \
             AND s.synced_at {cmp} r.created_at) <> {n} THEN \
             RAISE EXCEPTION 'tenants {ids}: not all hold key {key} {cmp} release {release}'; \
             END IF; END $zn$"
        ))
        .await?;
    Ok(())
}

/// Deletes the rows of `zn_tenant_sync` of `tenants`, as the framework before #849 did to a tenant
/// held for its numbers (when it held it, and again before the walk that moved it).
async fn forget(t: &zn_testkit::TestDb, tenants: &[i64]) -> Result {
    let ids = tenants
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    Admin::connect(t.owner_url())
        .await?
        .script(&format!(
            "DELETE FROM zn_tenant_sync WHERE tenant_id IN ({ids})"
        ))
        .await?;
    Ok(())
}

/// Gives every tenant's items numbers of their own.
async fn fix_all_numbers(t: &zn_testkit::TestDb) -> Result {
    Admin::connect(t.owner_url())
        .await?
        .script(
            "DO $zn$ DECLARE n int8; BEGIN FOR n IN SELECT id FROM zn_tenant LOOP \
             PERFORM set_config('zn.tenant_id', n::text, true); \
             UPDATE shop_item SET number = 'M' || n || '-' || id \
             WHERE tenant_id = n AND number IS NOT NULL; END LOOP; END $zn$",
        )
        .await?;
    Ok(())
}

/// A tenant held for its numbers whose data never moved under the release finished without the
/// index (outside every run, created after release 1) holds back that release's contract like any
/// tenant behind it, asked for or run first by a new target, and a plain run of the installed
/// target never refuses for it: it plans nothing, so nothing is recorded and no contract
/// runs, until a run moves it. Then the build runs, contracting release 2 first (#849).
#[tokio::test]
async fn a_tenant_held_for_its_numbers_that_never_moved_holds_back_the_contract() -> Result {
    let (t, executor, path) = repeating_in(false).await?;
    let modules = shop_numbered(&path, Shop::V1)?;
    // Tenant 3 is created after release 1 and never moved: no row at all.
    let t3 = new_tenant(&t, 3).await?;
    numbered(&t, t3, &[Some("N0007"), Some("N0007")]).await?;
    let first = run(&executor, &modules).await?;
    assert_eq!(first.release, Some(2));
    assert_eq!(held_counts(&first.held), [(1, 2), (3, 1)]);
    // T1's data moved (it was up to date), so it is stamped; tenant 3 still has no row.
    synced(&t, &[1], HELD, 2, true).await?;
    fix_all_numbers(&t).await?;
    // Asked to contract, or a new target: refused for tenant 3 alone, nothing changed.
    let releases = release_rows(&t).await?;
    let asked = executor.run(&modules, &[T1, T2], &contract()).await;
    assert!(
        matches!(&asked, Err(zn_install::InstallError::ContractBehind { release: 2, tenants, new_target: false }) if tenants == &[3]),
        "{asked:?}"
    );
    let v2 = shop_numbered(&path, Shop::V2)?;
    let new = run(&executor, &v2).await;
    assert!(
        matches!(&new, Err(zn_install::InstallError::ContractBehind { release: 2, tenants, new_target: true }) if tenants == &[3]),
        "{new:?}"
    );
    assert_eq!(release_rows(&t).await?, releases, "nothing recorded");
    // A plain run of the installed target is not refused: the build waits, the run's tenants move.
    let plain = run(&executor, &modules).await?;
    assert_eq!(
        (plain.release, plain.contracted, plain.ran),
        (None, None, 0)
    );
    assert_eq!(index(&Admin::connect(t.owner_url()).await?).await?, None);
    // Once a run moves tenant 3, the next run builds the index after release 2's contract.
    run_for(&executor, &modules, &[t3]).await?;
    synced(&t, &[3], HELD, 2, true).await?;
    let built = run(&executor, &modules).await?;
    assert_eq!((built.contracted, built.release), (Some(2), Some(3)));
    assert_eq!(
        index(&Admin::connect(t.owner_url()).await?).await?,
        Some(true)
    );
    Ok(())
}

/// An upgrade from the framework before #849, which deleted the row of a tenant held for its
/// numbers and wrote none when the walk moved it: such a tenant reads as behind the release finished
/// without the index. The contract's check runs in the schema half, before the walk, so the first
/// run of the installed target once the numbers are fixed would contract release 2 first and be
/// refused for it, as would every run after it, the walk never reached. Instead that run plans
/// without the build, records nothing, and its walk moves the tenants and records them with the
/// held key; the next run contracts release 2, builds and releases them. A new target first is
/// refused for them, and the same plain run is the way out.
#[tokio::test]
async fn tenants_held_for_numbers_by_the_framework_before_move_then_contract() -> Result {
    let (t, executor, path) = repeating().await?;
    let modules = shop_numbered(&path, Shop::V1)?;
    let first = run(&executor, &modules).await?;
    assert_eq!(first.release, Some(2));
    assert_eq!(held_counts(&first.held), [(1, 2), (2, 1)]);
    // As the framework before left them: no row for either held tenant.
    forget(&t, &[1, 2]).await?;
    fix_all_numbers(&t).await?;
    // A new target first: refused for both, nothing recorded.
    let releases = release_rows(&t).await?;
    let v2 = shop_numbered(&path, Shop::V2)?;
    let new = run(&executor, &v2).await;
    assert!(
        matches!(&new, Err(zn_install::InstallError::ContractBehind { release: 2, tenants, new_target: true }) if tenants == &[1, 2]),
        "{new:?}"
    );
    assert_eq!(release_rows(&t).await?, releases, "nothing recorded");
    // The first plain run: no build and no contract, both tenants moved and recorded, still held.
    let moving = run(&executor, &modules).await?;
    assert_eq!(
        (moving.release, moving.contracted, moving.ran),
        (None, None, 0)
    );
    assert_eq!(release_rows(&t).await?, releases, "nothing recorded");
    assert_eq!(held_counts(&moving.holds), [(1, 2), (2, 1)]);
    synced(&t, &[1, 2], HELD, 2, true).await?;
    // The next run contracts release 2, builds the index and releases both.
    let built = run(&executor, &modules).await?;
    assert_eq!((built.contracted, built.release), (Some(2), Some(3)));
    assert_eq!(
        index(&Admin::connect(t.owner_url()).await?).await?,
        Some(true)
    );
    assert!(built.holds.is_empty(), "{:?}", built.holds);
    let moved: Vec<i64> = built.tenants.iter().map(|r| r.tenant.0).collect();
    assert_eq!(moved, [1, 2]);
    // And the new target then installs.
    let next = run(&executor, &v2).await?;
    assert_eq!(next.release, Some(4));
    Ok(())
}

/// A plain run of `modules` for `tenants`.
async fn run_for(
    executor: &zn_install::Executor,
    modules: &[Module],
    tenants: &[TenantId],
) -> std::result::Result<zn_install::Outcome, zn_install::InstallError> {
    executor
        .run(modules, tenants, &zn_install::Options::default())
        .await
}
