//! A recompute page past the logic deadline (`zn_runtime::Limits::cpu`, 1 s of wall time on the
//! engine thread; docs/decisions.md section 5 "Recompute pages"): the page is rolled back and tried
//! again at half its rows, which stay halved for the rest of that compute group's pass over the
//! tenant, so a page too big for the deadline fixes itself; a page of one row still past it holds
//! only its tenant (`ZN-M130`) and the run moves the others; a later run that moves the tenant to the
//! target releases it, after its data or its module is fixed, resuming where the held run stopped
//! while the target is the same. Rule 17: a try past the deadline costs its reads and a rollback,
//! and a page that fits costs what it always did.
//!
//! The fixture's compute loops forever on a price of `99.99` (on any page) and on `77.77` on a page
//! of more than two rows, and allocates until its memory limit (`logic.memory`, `ZN-L602`, which
//! halves and holds alike) on `55.55` (on any page) and on `66.66` on a page of more than two rows
//! (`common::LOGIC`).

mod common;

use common::{Result, Shop, T1, T2, database, dec, insert, int, rows, txt};
use zn_install::{ComputeDeadline, Hold, Options, PageRows, record};
use zn_sql::query::{Cond, TableRef, TenantId, Update, Value};
use zn_sql::{Db, Ident};

fn item(price: &str) -> Vec<Option<Value>> {
    vec![Some(txt("thing")), Some(dec(price)), Some(int(1))]
}

async fn items(db: &Db, tenant: TenantId, prices: &[&str]) -> Result<Vec<i64>> {
    let all = prices.iter().map(|p| item(p)).collect();
    insert(db, tenant, "shop_item", &["name", "price", "qty"], all).await
}

/// The stored totals of `tenant`'s items, in id order.
async fn totals(db: &Db, tenant: TenantId) -> Result<Vec<Option<Value>>> {
    Ok(rows(db, tenant, "shop_item", &["total"])
        .await?
        .into_iter()
        .map(|mut r| r.remove(0))
        .collect())
}

fn decs(values: &[&str]) -> Vec<Option<Value>> {
    values.iter().map(|v| Some(dec(v))).collect()
}

/// Sets the price of `tenant`'s item `id`.
async fn price(db: &Db, tenant: TenantId, id: i64, to: &str) -> Result {
    let tx = db.begin(tenant).await?;
    tx.update(&Update {
        tenant,
        from: TableRef {
            table: Ident::new("shop_item")?,
            alias: Ident::new("i")?,
        },
        columns: vec![Ident::new("price")?],
        computed: Vec::new(),
        rows: vec![(id, vec![Some(dec(to))])],
        filter: Cond::True,
        old: Vec::new(),
        money: Vec::new(),
    })
    .await?;
    tx.commit().await?;
    Ok(())
}

/// The version of `shop` installed for `tenant`.
async fn shop_version(db: &Db, tenant: TenantId) -> Result<String> {
    let tx = db.begin(tenant).await?;
    let version = record::installed(&tx).await?["shop"].version.clone();
    tx.rollback().await?;
    Ok(version)
}

/// `rows` per page, and a compute deadline of 200 ms instead of 1 s, so each call past it costs
/// a fifth (still far above what these pages of a few rows need, also on a busy CI runner).
fn paged(rows: u64) -> Result<Options> {
    Ok(Options {
        page_rows: PageRows::new(rows)?,
        compute: ComputeDeadline::new(200)?,
        ..Options::default()
    })
}

/// `(tenant, code)` of each hold.
fn codes(holds: &[Hold]) -> Vec<(TenantId, &str)> {
    holds.iter().map(|h| (h.tenant, h.code.as_str())).collect()
}

/// `shop` at V2 with a bundle that no longer loops on `99.99`: the module fixed.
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

#[tokio::test]
async fn a_page_past_the_deadline_is_halved_until_it_fits_and_stays_halved_for_the_pass() -> Result
{
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    common::run(&executor, &path.shop(Shop::V1)?).await?;
    // T1's first page holds a row that is too slow on a page of more than two rows: 8 rows past
    // the deadline, 4 past it, then 2 fit, and the pass keeps 2 rows per page. T2 starts again at 8.
    let prices = [
        "77.77", "1.00", "2.00", "3.00", "4.00", "5.00", "6.00", "7.00",
    ];
    items(t.db(), T1, &prices).await?;
    items(t.db(), T2, &prices[1..]).await?;
    let v2 = path.shop(Shop::V2)?;
    let outcome = executor.run(&v2, &[T1, T2], &paged(8)?).await?;
    assert!(
        outcome.held.is_empty() && outcome.holds.is_empty(),
        "nobody held"
    );
    let [one, two] = outcome.tenants.as_slice() else {
        panic!("both tenants moved: {:?}", outcome.tenants);
    };
    assert_eq!((one.tenant, two.tenant), (T1, T2));
    assert_eq!(one.recomputed, 8);
    assert_eq!(one.paging.halvings, 2, "8 and 4 rows ran past the deadline");
    assert_eq!(
        one.paging.pages, 4,
        "then 2 rows per page for the rest of the pass"
    );
    assert_eq!(two.recomputed, 7);
    assert_eq!(
        two.paging.halvings, 0,
        "the halved size stays with its tenant"
    );
    assert_eq!(two.paging.pages, 1, "T2 at the configured 8 rows");
    assert_eq!(
        totals(t.db(), T1).await?,
        decs(&[
            "155.54", "2.00", "4.00", "6.00", "8.00", "10.00", "12.00", "14.00"
        ])
    );
    assert_eq!(
        totals(t.db(), T2).await?,
        decs(&["2.00", "4.00", "6.00", "8.00", "10.00", "12.00", "14.00"])
    );
    for tenant in [T1, T2] {
        assert_eq!(shop_version(t.db(), tenant).await?, "1.1.0");
    }
    assert!(
        rows(t.db(), T1, "zn_module_step", &["cursor"])
            .await?
            .is_empty(),
        "progress cleared"
    );
    Ok(())
}

#[tokio::test]
async fn a_row_past_the_deadline_alone_holds_only_its_tenant_and_a_rerun_resumes_there() -> Result {
    // T1's third row runs past the deadline on any page: its page of 2 rows is halved, the page of
    // that one row still runs past it, so T1 is held with ZN-M130 and keeps the page before; T2,
    // after it, is moved in the same run.
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    common::run(&executor, &path.shop(Shop::V1)?).await?;
    let ids = items(t.db(), T1, &["1.00", "2.00", "99.99", "4.00"]).await?;
    items(t.db(), T2, &["5.00"]).await?;
    let v2 = path.shop(Shop::V2)?;
    let options = paged(2)?;
    let outcome = executor.run(&v2, &[T1, T2], &options).await?;
    assert_eq!(codes(&outcome.held), [(T1, "ZN-M130")]);
    assert_eq!(outcome.holds, outcome.held, "the only hold at the end");
    let message = &outcome.held[0].message;
    assert!(
        message.starts_with(&format!(
            "ZN-M130: recomputing shop itemDouble on shop:item row {}: the call runs past the \
             logic deadline even on a page of one row (ZN-L601",
            ids[2]
        )),
        "{message}"
    );
    let moved: Vec<TenantId> = outcome.tenants.iter().map(|r| r.tenant).collect();
    assert_eq!(moved, [T2], "the tenant after the held one is moved");
    assert_eq!(totals(t.db(), T2).await?, decs(&["10.00"]));
    assert_eq!(shop_version(t.db(), T2).await?, "1.1.0");
    assert_eq!(
        codes(&zn_install::held(t.db(), &[T1, T2]).await?),
        [(T1, "ZN-M130")],
        "the hold the server's start reads"
    );
    assert_eq!(
        shop_version(t.db(), T1).await?,
        "1.0.0",
        "T1 stays where it was"
    );
    assert_eq!(
        totals(t.db(), T1).await?,
        [Some(dec("2.00")), Some(dec("4.00")), None, None],
        "the page before the slow row stays"
    );
    let steps = rows(t.db(), T1, "zn_module_step", &["cursor"]).await?;
    assert_eq!(steps, [vec![Some(int(ids[1]))]], "the cursor after it");

    // The same target again: T2 is up to date and skipped, T1 is tried again and held again.
    let again = executor.run(&v2, &[T1, T2], &options).await?;
    assert_eq!(again.skipped, 1);
    assert_eq!(codes(&again.held), [(T1, "ZN-M130")]);

    // Fix the row and run again: the same target resumes T1 at the slow row and releases it.
    price(t.db(), T1, ids[2], "3.00").await?;
    let released = executor.run(&v2, &[T1, T2], &options).await?;
    assert!(released.held.is_empty() && released.holds.is_empty());
    assert_eq!(released.skipped, 1, "T2 still up to date");
    let [report] = released.tenants.as_slice() else {
        panic!("only T1 moved: {:?}", released.tenants);
    };
    assert_eq!(report.tenant, T1);
    assert_eq!(report.recomputed, 2, "only the page it stopped at");
    assert_eq!(report.paging.halvings, 0, "the size starts again at 2");
    assert_eq!(
        totals(t.db(), T1).await?,
        decs(&["2.00", "4.00", "6.00", "8.00"])
    );
    assert_eq!(shop_version(t.db(), T1).await?, "1.1.0");
    assert_eq!(
        zn_install::held(t.db(), &[T1, T2]).await?,
        Vec::<Hold>::new()
    );
    Ok(())
}

#[tokio::test]
async fn a_later_run_with_the_compute_fixed_releases_the_held_tenant() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    common::run(&executor, &path.shop(Shop::V1)?).await?;
    let ids = items(t.db(), T1, &["99.99", "2.00"]).await?;
    items(t.db(), T2, &["5.00"]).await?;
    // With the contract run at once (`zn migrate --contract`, a single process): nobody is held
    // when the run starts, so its release is closed before the data steps, and the next target
    // has no contract to run first. With a release pending, a new target waits for the held
    // tenants (ZN-M091, decisions 5 "A hold holds back the contract"), as for a shipped-data hold.
    let options = paged(1)?;
    let contract = Options {
        contract: true,
        ..options.clone()
    };
    let outcome = executor
        .run(&path.shop(Shop::V2)?, &[T1, T2], &contract)
        .await?;
    assert!(outcome.contracted.is_some());
    assert_eq!(
        codes(&outcome.held),
        [(T1, "ZN-M130")],
        "one row: no halving, one more try"
    );
    assert!(
        outcome.held[0]
            .message
            .contains(&format!("shop:item row {}:", ids[0])),
        "{}",
        outcome.held[0].message
    );

    // The module fixed (a new bundle, so a new target): T1 recomputes from its first row and is
    // released; T2 moves to the new target too.
    let released = executor.run(&fixed(&path)?, &[T1, T2], &options).await?;
    assert!(released.held.is_empty() && released.holds.is_empty());
    let moved: Vec<TenantId> = released.tenants.iter().map(|r| r.tenant).collect();
    assert_eq!(moved, [T1, T2]);
    assert_eq!(released.tenants[0].recomputed, 2);
    assert_eq!(totals(t.db(), T1).await?, decs(&["199.98", "4.00"]));
    assert_eq!(shop_version(t.db(), T1).await?, "1.1.0");
    assert_eq!(
        zn_install::held(t.db(), &[T1, T2]).await?,
        Vec::<Hold>::new()
    );
    Ok(())
}

#[tokio::test]
async fn a_try_past_the_deadline_costs_its_reads_and_a_rollback_and_a_fitting_page_what_it_did()
-> Result {
    // Rule 17. The same four rows recomputed twice in two pages of 2, every row written: once at 2
    // rows per page with no slow row, and once at 4 with a slow first row, so the page of 4 runs
    // past the deadline and is halved to the same two pages. The second run sends exactly the
    // first run's statements plus the failed try's: its BEGIN, its locked read, its batch read and
    // its ROLLBACK. A page that fits sends what it sent before halving existed (the existing
    // `a_page_costs_the_same_statements_at_any_size_plus_one_per_extra_write` in data.rs).
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    common::run(&executor, &path.shop(Shop::V1)?).await?;
    let ids = items(t.db(), T1, &["1.00", "2.00", "3.00", "4.00"]).await?;
    let rebuilt = |n: u32| -> Result<Vec<zn_install::Module>> {
        let bundle = format!("{}\n// rebuilt {n}\n", common::LOGIC);
        let mut manifest = common::shop(Shop::V1);
        manifest["logic"]["sha256"] =
            serde_json::json!(zn_install::bundle::sha256_hex(bundle.as_bytes()));
        path.write(&manifest, Some(&bundle), None)?;
        path.load()
    };
    let (fits, fitting) =
        zn_testkit::measure(Box::pin(executor.run(&rebuilt(1)?, &[T1], &paged(2)?))).await;
    let fits = fits?;
    assert_eq!(fits.tenants[0].paging.pages, 2);
    assert_eq!(fits.tenants[0].paging.halvings, 0);
    // T2 moves too, so the next run's contract waits for no tenant behind (#849).
    executor.run(&rebuilt(1)?, &[T2], &paged(2)?).await?;

    // A slow first row and 4 rows per page: the page of 4 runs past the deadline, then two pages
    // of 2 fit, as in the first run. Every total cleared first so each page writes its rows again.
    price(t.db(), T1, ids[0], "77.77").await?;
    clear_totals(t.db(), &ids).await?;
    let (halved, halving) =
        zn_testkit::measure(Box::pin(executor.run(&rebuilt(2)?, &[T1], &paged(4)?))).await;
    let halved = halved?;
    assert_eq!(halved.tenants[0].paging.pages, 2);
    assert_eq!(halved.tenants[0].paging.halvings, 1);
    assert_eq!(
        totals(t.db(), T1).await?,
        decs(&["77.77", "2.00", "3.00", "4.00"])
    );
    assert_eq!(
        halving.statements,
        fitting.statements + TRY_PAST_THE_DEADLINE.statements,
        "{halving} against {fitting}"
    );
    assert_eq!(
        halving.round_trips,
        fitting.round_trips + TRY_PAST_THE_DEADLINE.round_trips,
        "{halving} against {fitting}"
    );
    assert_eq!(
        (halving.syncs, halving.prepares),
        (
            fitting.syncs + TRY_PAST_THE_DEADLINE.syncs,
            fitting.prepares + TRY_PAST_THE_DEADLINE.prepares
        ),
        "{halving} against {fitting}"
    );
    Ok(())
}

/// What one page try past the deadline sends (docs/decisions.md section 5 "Recompute pages", round
/// trips): its BEGIN (two statements, the tenant's setting with it, one round trip), the locked read
/// and the batch read of its own columns, and its ROLLBACK, which keeps the connection for the next
/// try.
const TRY_PAST_THE_DEADLINE: zn_testkit::Counts = zn_testkit::Counts {
    statements: 5,
    syncs: 4,
    prepares: 0,
    round_trips: 4,
};

/// Clears the stored total of every row of `ids`, as `zn_app`.
async fn clear_totals(db: &Db, ids: &[i64]) -> Result {
    let tx = db.begin(T1).await?;
    tx.update(&Update {
        tenant: T1,
        from: TableRef {
            table: Ident::new("shop_item")?,
            alias: Ident::new("i")?,
        },
        columns: vec![Ident::new("total")?],
        computed: Vec::new(),
        rows: ids.iter().map(|&id| (id, vec![None])).collect(),
        filter: Cond::True,
        old: Vec::new(),
        money: Vec::new(),
    })
    .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn a_one_row_page_gets_the_same_two_tries_a_halved_page_gets_before_the_hold() -> Result {
    // A page that held one row on its first try (here one row per page) gets one more try on a
    // fresh runtime before its tenant is held: two tries past the deadline, as many as a page of 2
    // halved to its slow row. The two runs, each on its own database, send the same statements.
    let held = async |prices: &[&str], rows: u64| -> Result<zn_testkit::Counts> {
        let (t, executor) = database().await?;
        let path = common::ModulePath::new()?;
        common::run(&executor, &path.shop(Shop::V1)?).await?;
        items(t.db(), T1, prices).await?;
        let v2 = path.shop(Shop::V2)?;
        let options = paged(rows)?;
        let (outcome, counts) =
            zn_testkit::measure(Box::pin(executor.run(&v2, &[T1], &options))).await;
        assert_eq!(codes(&outcome?.held), [(T1, "ZN-M130")]);
        Ok(counts)
    };
    let one_row = held(&["99.99"], 1).await?;
    let halved = held(&["99.99", "1.00"], 2).await?;
    assert_eq!(one_row, halved, "{one_row} against {halved}");
    Ok(())
}

#[tokio::test]
async fn a_page_out_of_memory_is_halved_like_one_past_the_deadline_and_one_row_holds() -> Result {
    // logic.memory (ZN-L602) halves the page with the same bound and second try as logic.timeout:
    // T1's first page of 8 holds a row that runs out of memory on a page of more than two rows,
    // so 8 and 4 are halved and 2 fit; T2's row runs out of memory alone, so after its one more
    // try T2 is held with ZN-M130 naming the memory limit.
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    common::run(&executor, &path.shop(Shop::V1)?).await?;
    items(
        t.db(),
        T1,
        &[
            "66.66", "1.00", "2.00", "3.00", "4.00", "5.00", "6.00", "7.00",
        ],
    )
    .await?;
    let slow = items(t.db(), T2, &["55.55"]).await?;
    // A deadline of 10 s, so the memory limit is always met first (`logic.timeout` never fires).
    let options = Options {
        compute: ComputeDeadline::new(10_000)?,
        ..paged(8)?
    };
    let outcome = executor
        .run(&path.shop(Shop::V2)?, &[T1, T2], &options)
        .await?;
    let [one] = outcome.tenants.as_slice() else {
        panic!("only T1 moved: {:?}", outcome.tenants);
    };
    assert_eq!(one.tenant, T1);
    assert_eq!(one.recomputed, 8);
    assert_eq!(one.paging.halvings, 2, "8 and 4 rows ran out of memory");
    assert_eq!(one.paging.pages, 4, "then 2 rows per page for the pass");
    assert_eq!(
        totals(t.db(), T1).await?,
        decs(&[
            "133.32", "2.00", "4.00", "6.00", "8.00", "10.00", "12.00", "14.00"
        ])
    );
    assert_eq!(codes(&outcome.held), [(T2, "ZN-M130")]);
    let message = &outcome.held[0].message;
    assert!(
        message.starts_with(&format!(
            "ZN-M130: recomputing shop itemDouble on shop:item row {}: the call runs out of the \
             logic memory limit even on a page of one row (ZN-L602",
            slow[0]
        )),
        "{message}"
    );
    Ok(())
}

// ── A refused build waited out once | #559, docs/decisions.md section 5 "Recompute pages" ──

/// `rows` per page, and compute calls answered in turn by `script`: `Some(ms)` a refused build of
/// the module's runtime carrying the rest of its window, `None` the real call.
fn refusing(rows: u64, script: &[Option<u64>]) -> Result<Options> {
    Ok(Options {
        page_clock: zn_install::PageClock::Refused(
            script
                .iter()
                .map(|w| w.map(std::time::Duration::from_millis))
                .collect(),
        ),
        ..paged(rows)?
    })
}

#[tokio::test]
async fn a_refused_build_is_waited_out_once_and_the_same_page_tried_again() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    common::run(&executor, &path.shop(Shop::V1)?).await?;
    items(t.db(), T1, &["1.00", "2.00", "3.00", "4.00"]).await?;
    let v2 = path.shop(Shop::V2)?;
    // Each page's first call is refused with 20 ms left of its window: waited out, then built.
    let script = [Some(20), None, Some(20)];
    let started = std::time::Instant::now();
    let outcome = executor.run(&v2, &[T1], &refusing(2, &script)?).await?;
    assert!(
        started.elapsed() >= std::time::Duration::from_millis(40),
        "both refusals were waited out"
    );
    assert!(outcome.held.is_empty(), "a refused build never holds");
    let [one] = outcome.tenants.as_slice() else {
        panic!("the tenant moved: {:?}", outcome.tenants);
    };
    assert_eq!(one.recomputed, 4, "every row");
    let p = one.paging;
    assert_eq!(
        (p.pages, p.halvings, p.second_tries, p.lock_retries),
        (2, 0, 0, 0),
        "the same pages of two rows, never halved: a refusal is not the batch's fault"
    );
    assert_eq!(
        totals(t.db(), T1).await?,
        decs(&["2.00", "4.00", "6.00", "8.00"])
    );
    assert_eq!(shop_version(t.db(), T1).await?, "1.1.0");
    Ok(())
}

#[tokio::test]
async fn a_build_refused_again_fails_the_step_and_the_next_run_resumes_from_its_cursor() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    common::run(&executor, &path.shop(Shop::V1)?).await?;
    let ids = items(t.db(), T1, &["1.00", "2.00", "3.00", "4.00"]).await?;
    let v2 = path.shop(Shop::V2)?;
    // The first page computes; the second is refused, waited out, and refused again.
    let failed = executor
        .run(&v2, &[T1], &refusing(2, &[None, Some(5), Some(5)])?)
        .await;
    let Err(e) = failed else {
        panic!("a second refusal fails the step");
    };
    assert_eq!(e.code(), "ZN-M081");
    assert!(
        matches!(&e, zn_install::InstallError::Logic { error, .. } if error.code.code() == "ZN-L608"),
        "{e}"
    );
    assert_eq!(
        totals(t.db(), T1).await?,
        vec![Some(dec("2.00")), Some(dec("4.00")), None, None],
        "the page before the refusal stays"
    );
    let steps = rows(t.db(), T1, "zn_module_step", &["cursor"]).await?;
    assert_eq!(steps, [vec![Some(int(ids[1]))]]);
    assert_eq!(shop_version(t.db(), T1).await?, "1.0.0", "not recorded yet");
    // The next run resumes after the first page, never redoing it.
    let outcome = executor.run(&v2, &[T1], &paged(2)?).await?;
    let [one] = outcome.tenants.as_slice() else {
        panic!("the tenant moved: {:?}", outcome.tenants);
    };
    assert_eq!((one.recomputed, one.paging.pages), (2, 1));
    assert_eq!(
        totals(t.db(), T1).await?,
        decs(&["2.00", "4.00", "6.00", "8.00"])
    );
    assert!(
        rows(t.db(), T1, "zn_module_step", &["cursor"])
            .await?
            .is_empty(),
        "progress cleared"
    );
    assert_eq!(shop_version(t.db(), T1).await?, "1.1.0");
    Ok(())
}
