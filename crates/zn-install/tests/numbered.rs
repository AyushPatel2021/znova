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

/// The tenant table with tenants 1 to `n` (the count of repeated numbers pages through it).
async fn tenants(t: &zn_testkit::TestDb, n: u32) -> Result {
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    m.apply(&zn_sql::ddl::FrameworkMigration {
        id: "test-0001-tenants",
        ops: zn_sql::control::tenant_tables(None)?,
    })
    .await?;
    m.unlock().await?;
    Admin::connect(t.owner_url())
        .await?
        .script(&format!(
            "INSERT INTO zn_tenant (name) SELECT 't' || i FROM generate_series(1, {n}) AS i"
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

/// The newest release recorded as an older framework's (`numbered_indexes` false).
async fn recorded_before(t: &zn_testkit::TestDb) -> Result {
    Admin::connect(t.owner_url())
        .await?
        .script(
            "UPDATE \"zn_schema_release\" SET \"numbered_indexes\" = false \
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
    // The run's log, kept as text: a current-thread test, so every event of the run lands here.
    let capture = Capture::default();
    let first = {
        let _logging = tracing::dispatcher::set_default(&tracing::Dispatch::new(capture.clone()));
        run(&executor, &modules).await?
    };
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
    // From the same per-tenant read the operator can run again.
    assert_eq!(
        repeated(&t).await?,
        expected,
        "the tenants whose numbers repeat, by id, each with its count"
    );
    // The next run builds the index again; refused again, it holds them again, and the held
    // tenants among the run's are visited but stay held, their target not recorded.
    let again = run(&executor, &modules).await?;
    assert_eq!(held_counts(&again.held), expected);
    assert!(again.release.is_some());
    assert!(!newest_numbered(&t).await?);
    assert!(
        again.tenants.is_empty(),
        "no held tenant moved: {:?}",
        again.tenants
    );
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
        older_files: false,
        numbered_held: true,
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
