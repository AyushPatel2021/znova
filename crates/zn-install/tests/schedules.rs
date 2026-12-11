//! Schedule states are written where a schedule is born (docs/decisions.md 2.3): the install executor
//! writes them for a new tenant and for a module installed or upgraded, so the job worker's
//! cross-tenant due listing (`zn_due_tenants`) finds the tenant without walking every tenant, and the
//! first tick computes the first firing (never one in the past).

mod common;

use common::{LOGIC, ModulePath, Shop, T1, T2, app_role, database, run, shop, shop_lock};
use serde_json::json;
use zn_sql::control::Migrator;
use zn_sql::ddl::AppRole;
use zn_sql::query::TenantId;
use zn_sql::queue::{self, PENDING_CRON, ScheduleState};
use zn_sql::{Db, Ident};
use zn_testkit::TestDb;

fn across_role() -> common::Result<AppRole> {
    let name = std::env::var("ZN_TEST_PG_ACROSS").unwrap_or_else(|_| "zn_across".to_owned());
    Ok(AppRole::new(Ident::new(&name)?)?)
}

/// The cross-tenant listings (`sql-0001-across`), applied as the owner.
async fn listings(t: &TestDb) -> common::Result {
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.lock().await?;
    for migration in zn_sql::across::framework_migrations(&app_role()?, &across_role()?)? {
        m.apply(&migration).await?;
    }
    m.unlock().await?;
    Ok(())
}

/// Tenants the listing finds with a due schedule, sorted.
async fn due(db: &Db) -> common::Result<Vec<TenantId>> {
    let page = db
        .due_tenants(zn_sql::across::Resume::default(), 100, 100)
        .await?;
    let mut tenants: Vec<TenantId> = page
        .tenants
        .iter()
        .filter(|d| d.schedules > 0)
        .map(|d| d.tenant)
        .collect();
    tenants.sort_by_key(|t| t.0);
    Ok(tenants)
}

async fn states(db: &Db, tenant: TenantId) -> common::Result<Vec<ScheduleState>> {
    let tx = db.begin(tenant).await?;
    let mut states = queue::schedules(&tx).await?;
    tx.rollback().await?;
    states.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(states)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_tenant_and_an_upgrade_that_adds_a_schedule_are_due() -> common::Result {
    let (t, executor) = database().await?;
    listings(&t).await?;
    let path = ModulePath::new()?;
    // Born: both tenants get the framework sweep, pending and due now.
    run(&executor, &path.shop(Shop::V1)?).await?;
    assert_eq!(due(t.db()).await?, [T1, T2], "new tenants are due");
    let born = states(t.db(), T1).await?;
    assert_eq!(born.len(), 1);
    assert_eq!(
        (born[0].name.as_str(), born[0].cron.as_str()),
        (zn_jobs::SWEEP_SCHEDULE, PENDING_CRON)
    );
    // The first tick computes the first firing, in the future, and enqueues nothing.
    let sweep = zn_jobs::sweep_schedule()?;
    for tenant in [T1, T2] {
        let ticked = zn_jobs::tick(t.db(), tenant, std::slice::from_ref(&sweep)).await?;
        assert!(ticked.ran && ticked.enqueued.is_empty(), "{ticked:?}");
    }
    assert_eq!(
        due(t.db()).await?,
        Vec::<TenantId>::new(),
        "nothing due until the firing"
    );
    let ticked = states(t.db(), T1).await?;
    // Running the executor again changes nothing that is already at its cron.
    run(&executor, &path.shop(Shop::V1)?).await?;
    assert_eq!(
        states(t.db(), T1).await?,
        ticked,
        "an unchanged state keeps its firing"
    );
    assert_eq!(due(t.db()).await?, Vec::<TenantId>::new());

    // An upgrade that adds a schedule: pending again for every tenant, so they are due.
    let mut upgraded = shop(Shop::V1);
    upgraded["module"]["version"] = json!("1.0.1");
    upgraded["schedules"] = json!([{
        "name": "tidy", "label": "Tidy", "help": "Tidies the items", "cron": "0 3 * * *",
        "function": "itemTotal", "run_as": "shop:user"
    }]);
    path.write(&upgraded, Some(LOGIC), Some(&shop_lock(Shop::V1)))?;
    run(&executor, &path.load()?).await?;
    assert_eq!(
        due(t.db()).await?,
        [T1, T2],
        "the new schedule makes them due"
    );
    let after = states(t.db(), T1).await?;
    let names: Vec<(&str, &str)> = after
        .iter()
        .map(|s| (s.name.as_str(), s.cron.as_str()))
        .collect();
    assert!(names.contains(&("shop:tidy", PENDING_CRON)), "{names:?}");
    assert!(
        after
            .iter()
            .any(|s| s.name == zn_jobs::SWEEP_SCHEDULE && ticked.contains(s)),
        "the sweep kept its firing: {after:?}"
    );

    // A schedule removed by the next upgrade loses its state, so it never keeps a tenant due.
    let mut removed = shop(Shop::V1);
    removed["module"]["version"] = json!("1.0.2");
    path.write(&removed, Some(LOGIC), Some(&shop_lock(Shop::V1)))?;
    run(&executor, &path.load()?).await?;
    let gone = states(t.db(), T1).await?;
    assert!(gone.iter().all(|s| s.name != "shop:tidy"), "{gone:?}");
    Ok(())
}
