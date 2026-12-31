//! Schedule states are written where a schedule is born (docs/decisions.md 2.3): the install executor
//! writes them for a new tenant and for a module installed or upgraded, so the job worker's
//! cross-tenant due listing (`zn_due_tenants`) finds the tenant without walking every tenant, and the
//! first tick computes the first firing (never one in the past).

mod common;

use common::{LOGIC, ModulePath, Shop, T1, T2, database, run, shop, shop_lock};
use serde_json::json;
use zn_sql::Db;
use zn_sql::query::TenantId;
use zn_sql::queue::{self, PENDING_CRON, ScheduleState};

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

// ── a release and a tick at once | #994 ──

const TIDY: &str = "shop:tidy";

/// The shop with a monthly schedule, installed for both tenants, T1 then held and behind (so the next
/// run moves it and releases it), its schedule marked missed until its next regular firing.
async fn held_with_a_missed_firing(
    path: &ModulePath,
) -> common::Result<(
    zn_testkit::TestDb,
    zn_install::Executor,
    Vec<zn_install::Module>,
)> {
    let (t, executor) = database().await?;
    // Both modules written, then the shop again with its schedule.
    path.shop(Shop::V1)?;
    let mut with_schedule = shop(Shop::V1);
    with_schedule["schedules"] = json!([{
        "name": "tidy", "label": "Tidy", "help": "Tidies the items", "cron": "0 3 1 * *",
        "function": "itemTotal", "run_as": "shop:user"
    }]);
    path.write(&with_schedule, Some(LOGIC), Some(&shop_lock(Shop::V1)))?;
    let modules = path.load()?;
    run(&executor, &modules).await?;
    hold(&t, T1).await?;
    zn_sql::control::Migrator::connect(t.owner_url(), 2000)
        .await?
        .forget_synced(&[T1])
        .await?;
    assert!(tick_held(t.db()).await?.ran, "the first firing");
    due_now(&t).await?;
    let missed = tick_held(t.db()).await?;
    assert_eq!(
        (missed.skipped, missed.deferred),
        (vec![TIDY.to_owned()], 0)
    );
    assert_eq!(tidy(t.db()).await?, (true, false), "missed, not due");
    Ok((t, executor, modules))
}

async fn hold(t: &zn_testkit::TestDb, tenant: TenantId) -> common::Result {
    let values = vec![vec![
        Some(common::txt("ZN-M090")),
        Some(common::txt("ZN-M090: held by the test")),
    ]];
    common::insert(
        t.db(),
        tenant,
        "zn_tenant_hold",
        &["code", "message"],
        values,
    )
    .await?;
    Ok(())
}

/// Every schedule of T1 due a minute ago.
async fn due_now(t: &zn_testkit::TestDb) -> common::Result {
    zn_sql::admin::Admin::connect(t.owner_url())
        .await?
        .script(
            "UPDATE zn_job_schedule SET next_at = now() - interval '1 minute' WHERE tenant_id = 1",
        )
        .await?;
    Ok(())
}

/// One tick of T1's schedule by a worker whose view calls T1 held.
async fn tick_held(db: &Db) -> common::Result<zn_jobs::Ticked> {
    let cron = "0 3 1 * *";
    let schedule = zn_jobs::Schedule {
        name: TIDY.into(),
        cron_text: cron.into(),
        cron: zn_engine::cron::Cron::parse(cron).map_err(|e| e.to_string())?,
        job: zn_jobs::NewJob::new(TIDY, json!({}), zn_jobs::RunAs::Role("shop:user".into())),
    };
    Ok(zn_jobs::tick_spread(
        db,
        T1,
        &[schedule],
        std::time::Duration::ZERO,
        zn_jobs::Admit::Held,
        &zn_jobs::Handlers::new(),
    )
    .await?)
}

/// Whether T1's schedule is marked missed, and whether it is due.
async fn tidy(db: &Db) -> common::Result<(bool, bool)> {
    let tx = db.begin(T1).await?;
    let now = queue::try_tick(&tx).await?.ok_or("the tick lock is free")?;
    let states = queue::schedules(&tx).await?;
    tx.rollback().await?;
    let st = states.iter().find(|s| s.name == TIDY).ok_or("no state")?;
    Ok((st.missed, st.next_at <= now))
}

/// Resolves once a session of `t` waits for a lock of `kind` (`pg_locks.locktype`); a hang guard of
/// 3,000 tries.
async fn waiting(t: &zn_testkit::TestDb, kind: &str) -> common::Result {
    for _ in 0..3000 {
        if waits(t, kind).await? {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    Err(format!("nothing waited for a {kind} lock").into())
}

/// A tick that read the hold before the release ends first: the release waits for it, so its wake
/// sees the mark that tick wrote. Without the wait the tick's write lands on the woken row and the
/// firing is lost until its next regular time.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_waits_for_the_tick_that_still_saw_the_hold() -> common::Result {
    let path = ModulePath::new()?;
    let (t, executor, modules) = held_with_a_missed_firing(&path).await?;
    // The running tick: its lock taken, its states read while the hold was there.
    let tick = t.db().begin(T1).await?;
    let now = queue::try_tick(&tick)
        .await?
        .ok_or("the tick lock is free")?;
    let mut marked = queue::schedules(&tick).await?;
    marked.retain(|s| s.name == TIDY);
    for s in &mut marked {
        s.missed = true;
        s.next_at = now + 1_000_000;
    }
    let options = zn_install::Options::default();
    let release = executor.run(&modules, &[T1], &options);
    let behind_it = async {
        waiting(&t, "advisory").await?;
        queue::set_schedules(&tick, &marked).await?;
        tick.commit().await?;
        common::Result::Ok(())
    };
    let (released, ticked) = tokio::join!(release, behind_it);
    ticked?;
    released?;
    assert_eq!(zn_install::held(t.db(), &[T1]).await?, []);
    assert_eq!(tidy(t.db()).await?, (true, true), "the release woke it");
    Ok(())
}

/// A release that began first keeps the ticks out until it commits: the tick gives up at once and
/// writes nothing, and the next one, still on a view that calls T1 held, puts the woken firing off
/// instead of missing it.
#[tokio::test(flavor = "multi_thread")]
async fn a_tick_during_a_release_writes_nothing() -> common::Result {
    let path = ModulePath::new()?;
    let (t, executor, modules) = held_with_a_missed_firing(&path).await?;
    // The release stops at the hold row another session holds, its tick lock taken.
    let holder = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    holder
        .script("BEGIN; SELECT 1 FROM zn_tenant_hold WHERE tenant_id = 1 FOR UPDATE")
        .await?;
    let options = zn_install::Options::default();
    let release = executor.run(&modules, &[T1], &options);
    let during = async {
        waiting(&t, "transactionid").await?;
        let ticked = tick_held(t.db()).await?;
        holder.script("ROLLBACK").await?;
        common::Result::Ok(ticked)
    };
    let (released, ticked) = tokio::join!(release, during);
    assert_eq!(ticked?, zn_jobs::Ticked::default(), "no tick meanwhile");
    released?;
    assert_eq!(tidy(t.db()).await?, (true, true), "woken");
    let after = tick_held(t.db()).await?;
    assert_eq!((after.skipped, after.deferred), (vec![TIDY.to_owned()], 1));
    assert_eq!(tidy(t.db()).await?, (true, false), "put off, still marked");
    Ok(())
}

/// Rule 17: moving a tenant that was held costs, over moving the same tenant unheld, the read of its
/// hold, the wait for its tick, the hold's delete and the wake, one round trip each.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_adds_the_wait_for_the_tick_and_nothing_else() -> common::Result {
    let path = ModulePath::new()?;
    let (t, executor, modules) = held_with_a_missed_firing(&path).await?;
    let options = zn_install::Options::default();
    let mut sent = Vec::new();
    for _ in 0..2 {
        let (done, counts) =
            zn_testkit::measure(Box::pin(executor.run(&modules, &[T1], &options))).await;
        done?;
        sent.push(counts);
        zn_sql::control::Migrator::connect(t.owner_url(), 2000)
            .await?
            .forget_synced(&[T1])
            .await?;
    }
    let [held, free] = sent.as_slice() else {
        return Err("two runs".into());
    };
    assert_eq!(
        (held.statements, held.round_trips),
        (free.statements + 4, free.round_trips + 4),
        "{held:?} {free:?}"
    );
    Ok(())
}

/// A tick lock held past one try's lock timeout ends the try, not the run: the release is tried
/// again, and once the lock is let go the run ends with the hold gone and the firing woken.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_that_lost_its_wait_is_tried_again() -> common::Result {
    let path = ModulePath::new()?;
    let (t, executor, modules) = held_with_a_missed_firing(&path).await?;
    let tick = t.db().begin(T1).await?;
    queue::try_tick(&tick)
        .await?
        .ok_or("the tick lock is free")?;
    // A pause of one to two seconds between the tries, so the gap below is always seen.
    let options = zn_install::Options {
        retry: zn_install::Retry {
            first_delay: std::time::Duration::from_secs(2),
            ..zn_install::Retry::DEFAULT
        },
        ..zn_install::Options::default()
    };
    let release = executor.run(&modules, &[T1], &options);
    let past_a_try = async {
        waiting(&t, "advisory").await?;
        while waits(&t, "advisory").await? {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(zn_install::held(t.db(), &[T1]).await?.len(), 1, "held yet");
        tick.rollback().await?;
        common::Result::Ok(())
    };
    let (released, let_go) = tokio::join!(release, past_a_try);
    let_go?;
    released?;
    assert_eq!(zn_install::held(t.db(), &[T1]).await?, []);
    assert_eq!(tidy(t.db()).await?, (true, true), "the release woke it");
    Ok(())
}

/// Whether a session of `t` waits for a lock of `kind` now.
async fn waits(t: &zn_testkit::TestDb, kind: &str) -> common::Result<bool> {
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    let seen = owner
        .script(&format!(
            "DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_locks l JOIN pg_stat_activity a \
             ON a.pid = l.pid WHERE a.datname = current_database() AND NOT l.granted \
             AND l.locktype = '{kind}') THEN RAISE EXCEPTION 'none'; END IF; END $$"
        ))
        .await;
    Ok(seen.is_ok())
}
