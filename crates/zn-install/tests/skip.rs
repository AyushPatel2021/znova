//! Tenants already up to date are skipped (docs/decisions.md 5 "Tenants already up to date"), against
//! Postgres 18 as `zn_app`: a run with nothing to do finds them in one statement whatever their
//! number, and every kind of change still moves the tenants it concerns: a manifest, the logic
//! alone, a module added, a tenant's finished target recorded by other code, a new tenant, and a run
//! that stopped part way. Changed and demo data files and held tenants are in `shipped.rs`.

mod common;

use common::{Result, Shop, T1, T2, database, dec, insert, int, run, txt};
use zn_install::{Executor, Module, Options};
use zn_sql::control::Migrator;
use zn_sql::query::TenantId;

const T3: TenantId = TenantId(3);
const T4: TenantId = TenantId(4);

fn moved(outcome: &zn_install::Outcome) -> Vec<TenantId> {
    outcome.tenants.iter().map(|r| r.tenant).collect()
}

/// The run's key of `modules` for the data half, as the executor computes it.
fn key(modules: &[Module]) -> Result<String> {
    let target: Vec<_> = modules.iter().map(|m| m.manifest.clone()).collect();
    let mut raw = Vec::new();
    for module in modules {
        raw.extend(zn_install::shipped::read(module)?);
    }
    Ok(zn_install::sync::key(
        &zn_install::sync::code(),
        &target,
        &raw,
        false,
    )?)
}

async fn synced(t: &zn_testkit::TestDb, key: &str, tenants: &[TenantId]) -> Result<Vec<TenantId>> {
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    Ok(m.synced_among(key, tenants).await?)
}

/// `people` and `shop` V1 with a bundle unlike any before (the same logic, a comment more).
fn rebuilt(path: &common::ModulePath, n: u32) -> Result<Vec<Module>> {
    let bundle = format!("{}\n// rebuilt {n}\n", common::LOGIC);
    let mut manifest = common::shop(Shop::V1);
    manifest["logic"]["sha256"] =
        serde_json::json!(zn_install::bundle::sha256_hex(bundle.as_bytes()));
    path.write(&manifest, Some(&bundle), None)?;
    path.load()
}

async fn again(
    executor: &Executor,
    modules: &[Module],
    tenants: &[TenantId],
) -> Result<zn_install::Outcome> {
    Ok(executor.run(modules, tenants, &Options::default()).await?)
}

#[tokio::test]
async fn a_run_with_nothing_to_do_finds_every_tenant_in_one_statement() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let v1 = path.shop(Shop::V1)?;
    let all = [T1, T2, T3, T4];
    let first = again(&executor, &v1, &all).await?;
    assert_eq!((moved(&first), first.skipped), (all.to_vec(), 0));
    assert_eq!(synced(&t, &key(&v1)?, &all).await?, all, "each recorded");

    // Nothing changed: no tenant moved, none held, and the statements do not grow with tenants.
    let (one, for_one) =
        zn_testkit::measure(Box::pin(executor.run(&v1, &[T1], &Options::default()))).await;
    let one = one?;
    assert_eq!((moved(&one), one.skipped), (vec![], 1));
    let (four, for_four) =
        zn_testkit::measure(Box::pin(executor.run(&v1, &all, &Options::default()))).await;
    let four = four?;
    assert_eq!((moved(&four), four.skipped), (vec![], 4));
    assert!(four.held.is_empty() && four.holds.is_empty());
    assert_eq!(for_four, for_one, "four tenants cost what one costs");
    // The tenant walk sent 22 statements per tenant; the whole run is now a constant 7: the data
    // role, the lock, the schema half's reads (the relaxed-column mark read with the releases,
    // and written only when it names another release or G: docs/decisions.md section 3 "A field
    // made optional during a rolling deploy") and one for every tenant's finished target. The
    // partition step the audit log brought (the first partitioned framework table) sends nothing:
    // the releases read also says it has no work (docs/decisions.md 5 "Tenants already up to
    // date").
    assert_eq!(
        (for_one.statements, for_one.round_trips),
        (7, 7),
        "{for_one:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_changed_manifest_or_logic_moves_every_tenant() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    run(&executor, &path.shop(Shop::V1)?).await?;
    let item = vec![Some(txt("thing")), Some(dec("2.00")), Some(int(3))];
    insert(
        t.db(),
        T1,
        "shop_item",
        &["name", "price", "qty"],
        vec![item],
    )
    .await?;
    // The same models but another bundle: the logic alone changed, so its computes run again.
    let logic = rebuilt(&path, 1)?;
    let relogic = again(&executor, &logic, &[T1, T2]).await?;
    assert_eq!((moved(&relogic), relogic.skipped), (vec![T1, T2], 0));
    assert_eq!(relogic.tenants[0].recomputed, 1, "T1's item computed again");
    assert_eq!(again(&executor, &logic, &[T1, T2]).await?.skipped, 2);
    // A new manifest (V2 adds a field and a model).
    let v2 = path.shop(Shop::V2)?;
    let upgraded = again(&executor, &v2, &[T1, T2]).await?;
    assert_eq!((moved(&upgraded), upgraded.skipped), (vec![T1, T2], 0));
    assert_eq!(again(&executor, &v2, &[T1, T2]).await?.skipped, 2);
    Ok(())
}

#[tokio::test]
async fn a_module_added_or_a_new_tenant_moves_only_what_it_concerns() -> Result {
    let (_t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    path.write(&common::people(), None, Some(&common::empty_lock()))?;
    let people = path.load()?;
    again(&executor, &people, &[T1, T2]).await?;
    assert_eq!(again(&executor, &people, &[T1, T2]).await?.skipped, 2);
    // `shop` joins `people`: every tenant gets it.
    let both = path.shop(Shop::V1)?;
    let added = again(&executor, &both, &[T1, T2]).await?;
    assert_eq!((moved(&added), added.skipped), (vec![T1, T2], 0));
    assert_eq!(added.tenants[0].modules, ["shop"]);
    // A new tenant: only it runs.
    let grown = again(&executor, &both, &[T1, T2, T3]).await?;
    assert_eq!((moved(&grown), grown.skipped), (vec![T3], 2));
    Ok(())
}

#[tokio::test]
async fn a_tenant_whose_finished_target_has_another_key_runs_again() -> Result {
    // Another release of the framework code writes another key (`sync::code`): its tenants run
    // once more, the others are skipped.
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let v1 = path.shop(Shop::V1)?;
    run(&executor, &v1).await?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    m.mark_synced(&[T1], "the target of another release of the code")
        .await?;
    let outcome = again(&executor, &v1, &[T1, T2]).await?;
    assert_eq!((moved(&outcome), outcome.skipped), (vec![T1], 1));
    assert_eq!(synced(&t, &key(&v1)?, &[T1, T2]).await?, [T1, T2]);
    Ok(())
}

#[tokio::test]
async fn a_run_that_stopped_part_way_leaves_no_tenant_to_skip() -> Result {
    // A run forgets the finished targets of the tenants it moves before it touches any of them, so
    // a tenant it stopped in (here T2, on a compute that throws, with a step cursor left) or
    // never reached (T3) has none, and the next run moves it whatever its target; a tenant it moved
    // in full before the stop (T1) is recorded and skipped next time.
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let v1 = path.shop(Shop::V1)?;
    let all = [T1, T2, T3];
    again(&executor, &v1, &all).await?;
    assert_eq!(synced(&t, &key(&v1)?, &all).await?, all);
    let item = |p: &str| vec![Some(txt("thing")), Some(dec(p)), Some(int(1))];
    let ids = insert(
        t.db(),
        T2,
        "shop_item",
        &["name", "price", "qty"],
        vec![item("1.00"), item("13.00")],
    )
    .await?;
    let paged = Options {
        page_rows: zn_install::PageRows::new(1)?,
        ..Options::default()
    };
    let v2 = path.shop(Shop::V2)?;
    let failed = executor.run(&v2, &all, &paged).await;
    assert!(
        matches!(failed, Err(zn_install::InstallError::Logic { .. })),
        "{failed:?}"
    );
    let steps = common::rows(t.db(), T2, "zn_module_step", &["cursor"]).await?;
    assert_eq!(steps.len(), 1, "a step cursor left behind");
    assert_eq!(synced(&t, &key(&v1)?, &all).await?, Vec::<TenantId>::new());
    assert_eq!(
        synced(&t, &key(&v2)?, &all).await?,
        [T1],
        "only T1 finished"
    );

    // Fixed, the next run moves the two it did not finish and skips T1.
    let tx = t.db().begin(T2).await?;
    tx.update(&zn_sql::query::Update {
        tenant: T2,
        from: zn_sql::query::TableRef {
            table: zn_sql::Ident::new("shop_item")?,
            alias: zn_sql::Ident::new("i")?,
        },
        columns: vec![zn_sql::Ident::new("price")?],
        computed: Vec::new(),
        rows: vec![(ids[1], vec![Some(dec("3.00"))])],
        filter: zn_sql::query::Cond::True,
        old: Vec::new(),
    })
    .await?;
    tx.commit().await?;
    let resumed = executor.run(&v2, &all, &paged).await?;
    assert_eq!((moved(&resumed), resumed.skipped), (vec![T2, T3], 1));
    assert_eq!(synced(&t, &key(&v2)?, &all).await?, all);
    Ok(())
}

#[tokio::test]
async fn finished_targets_go_10000_tenants_per_statement_and_any_number_works() -> Result {
    // Tenant ids are paged, never refused: 10,000 per statement, one more for the 10,001st.
    let (t, _executor) = database().await?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    let page = zn_sql::control::SYNC_PAGE;
    let ids = |n: usize| -> Vec<TenantId> {
        (1..=n)
            .map(|i| TenantId(i64::try_from(i).unwrap_or(i64::MAX)))
            .collect()
    };
    for (n, statements) in [(page, 1), (page + 1, 2)] {
        let tenants = ids(n);
        let (marked, sent) = zn_testkit::measure(m.mark_synced(&tenants, "k")).await;
        marked?;
        assert_eq!(sent.statements, statements, "mark {n}");
        let (found, sent) = zn_testkit::measure(m.synced_among("k", &tenants)).await;
        assert_eq!(found?, tenants, "every one found, in order");
        assert_eq!(sent.statements, statements, "read {n}");
        assert_eq!(m.synced_among("other", &tenants).await?, []);
        let (forgot, sent) = zn_testkit::measure(m.forget_synced(&tenants)).await;
        forgot?;
        assert_eq!(sent.statements, statements, "forget {n}");
        assert_eq!(m.synced_among("k", &tenants).await?, []);
    }
    let (none, sent) = zn_testkit::measure(m.synced_among("k", &[])).await;
    assert_eq!(
        (none?, sent.statements),
        (vec![], 0),
        "no tenant, no statement"
    );
    Ok(())
}

/// What one tenant moved again sends with nothing to change in it, 21 statements in 17 round trips
/// (its data steps and its release check, and its delete phase key tried, its delete jobs read and
/// the key released, docs/decisions.md 5 "The install waits for delete jobs"): the same for every
/// tenant, whatever their number (CLAUDE.md rule 17). A run moving n tenants sends its constant part (7, the finished targets read
/// included, the partition step skipped), one listing of the held tenants, one statement making the audit
/// heads (one more per 500 tenants), one forget, one record (one more of each per 10,000 tenants) and
/// n times this. Each tenant's own hold read (4 statements in 3 round trips) went with
/// the listing (docs/decisions.md 5 "Holds read once for every tenant").
const PER_TENANT: (u32, u32) = (21, 17);
/// The listing of the held tenants a run with a tenant to move sends once (`zn_held_tenants`).
const HOLDS_LISTED: u32 = 1;
/// The audit heads a run with a tenant to move makes for those that have none, one statement per
/// 500 tenants (docs/decisions.md 7.7 "As built (AUDIT-1 part 1)").
const HEADS: u32 = 1;

#[tokio::test]
async fn a_run_that_moves_n_tenants_costs_one_forget_one_record_and_a_fixed_walk_each() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let v1 = path.shop(Shop::V1)?;
    let all = [T1, T2, T3, T4];
    again(&executor, &v1, &all).await?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    let measured = |options: Options| {
        let executor = &executor;
        let v1 = &v1;
        async move {
            let (outcome, sent) =
                zn_testkit::measure(Box::pin(executor.run(v1, &all, &options))).await;
            Result::<_>::Ok((outcome?, sent))
        }
    };
    let (none, base) = measured(Options::default()).await?;
    assert_eq!((moved(&none), none.skipped), (vec![], 4));
    let budget = |n: u32, read: u32| {
        (
            base.statements - 1 + read + HOLDS_LISTED + HEADS + 2 + n * PER_TENANT.0,
            base.round_trips - 1 + read + HOLDS_LISTED + HEADS + 2 + n * PER_TENANT.1,
        )
    };
    // n stale tenants: the run's constant part, one listing of the held tenants, one forget and one
    // record for all of them, and a fixed walk each.
    for stale in [&[T1][..], &[T1, T2, T3][..]] {
        m.forget_synced(stale).await?;
        let (outcome, sent) = measured(Options::default()).await?;
        assert_eq!(
            (moved(&outcome), outcome.skipped),
            (stale.to_vec(), 4 - stale.len())
        );
        let n = u32::try_from(stale.len())?;
        assert_eq!(
            (sent.statements, sent.round_trips),
            budget(n, 1),
            "{n}: {sent:?}"
        );
    }
    // Every tenant forced: no read of the finished targets, the same forget, record and walks.
    let forced = Options {
        tenants: zn_install::Tenants::All,
        ..Options::default()
    };
    let (outcome, sent) = measured(forced).await?;
    assert_eq!((moved(&outcome), outcome.skipped), (all.to_vec(), 0));
    assert_eq!(
        (sent.statements, sent.round_trips),
        budget(4, 0),
        "{sent:?}"
    );
    assert_eq!(
        synced(&t, &key(&v1)?, &all).await?,
        all,
        "each recorded again"
    );
    Ok(())
}

// ── a contract waits for every tenant of its release | #849 ──

#[tokio::test]
async fn the_tenants_behind_a_release_are_read_10000_per_statement() -> Result {
    // Behind: no finished target, or one recorded before the release was; paged, never refused.
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let v1 = path.shop(Shop::V1)?;
    let ran = executor.run(&v1, &[T1], &Options::default()).await?;
    let release = ran.release.ok_or("no release")?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    assert_eq!(m.behind_among(release, &[T2, T1]).await?, [T2]);
    // A release recorded after every finished target leaves every tenant behind, as does one that
    // is not there.
    assert_eq!(m.behind_among(release + 1_000, &[T1]).await?, [T1]);
    let page = zn_sql::control::SYNC_PAGE;
    let ids = |n: usize| -> Vec<TenantId> {
        (1..=n)
            .map(|i| TenantId(i64::try_from(i).unwrap_or(i64::MAX)))
            .collect()
    };
    for (n, statements) in [(page, 1), (page + 1, 2)] {
        let tenants = ids(n);
        let (behind, sent) = zn_testkit::measure(m.behind_among(release, &tenants)).await;
        let expected: Vec<TenantId> = tenants.iter().copied().filter(|t| *t != T1).collect();
        assert_eq!(behind?, expected, "all but T1, in order");
        assert_eq!(sent.statements, statements, "read {n}");
        m.mark_synced(&tenants, "k").await?;
        assert_eq!(m.behind_among(release, &tenants).await?, []);
        m.forget_synced(&tenants).await?;
        m.mark_synced(&[T1], "k").await?;
    }
    let (none, sent) = zn_testkit::measure(m.behind_among(release, &[])).await;
    assert_eq!(
        (none?, sent.statements),
        (vec![], 0),
        "no tenant, no statement"
    );
    Ok(())
}
