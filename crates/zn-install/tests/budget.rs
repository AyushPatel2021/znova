//! The recompute page budget (`ZN_INSTALL_PAGE_BUDGET_MS`, docs/decisions.md section 5 "Recompute
//! pages", "Page budget"), against Postgres 18 as `zn_app`: a page that holds its rows past the
//! budget, from its locking read to its commit, keeps what it did and the next pages ask for half
//! the rows it held; after four pages in a row held within half the budget the rows double again,
//! never above what a compute call past its deadline left; a page within the budget, at it
//! included, changes nothing; the next tenant starts again at the configured rows. A page of more
//! than one row whose statement runs past the page's statement bound is rolled back and tried at
//! half its rows, and a page of one row runs without that bound. Every row is still recomputed.
//!
//! The holds are scripted (`PageClock::Holds`, the feature `test-clock`), so which page overruns is
//! decided by the test, never by how fast the machine is; only the statement bound's test uses the
//! wall clock, with a trigger that sleeps far past that bound.

mod common;

use std::time::Duration;

use common::{Result, Shop, T1, T2, database, dec, insert, int, rows, txt};
use zn_install::{ComputeDeadline, Options, PageBudget, PageClock, PageLock, PageRows};
use zn_sql::Db;
use zn_sql::admin::Admin;
use zn_sql::query::{TenantId, Value};

/// Items of `tenant` with these prices.
async fn priced(db: &Db, tenant: TenantId, prices: &[String]) -> Result<Vec<i64>> {
    let all = prices
        .iter()
        .map(|p| vec![Some(txt("thing")), Some(dec(p)), Some(int(1))])
        .collect();
    insert(db, tenant, "shop_item", &["name", "price", "qty"], all).await
}

/// The prices 1.10, 2.10, ... up to `n` (never the fixture's refused 13.00).
fn prices(n: u32) -> Vec<String> {
    (1..=n).map(|i| format!("{i}.10")).collect()
}

/// `n` items of `tenant` priced as [`prices`].
async fn items(db: &Db, tenant: TenantId, n: u32) -> Result<Vec<i64>> {
    priced(db, tenant, &prices(n)).await
}

/// The stored totals of `tenant`'s items, in id order.
async fn totals(db: &Db, tenant: TenantId) -> Result<Vec<Option<Value>>> {
    Ok(rows(db, tenant, "shop_item", &["total"])
        .await?
        .into_iter()
        .map(|mut r| r.remove(0))
        .collect())
}

/// The totals `Shop::V2` stores for `prices`: twice each.
fn doubled(prices: &[String]) -> Vec<Option<Value>> {
    prices
        .iter()
        .map(|p| {
            let cents: u64 = p.replace('.', "").parse().unwrap_or_default();
            Some(dec(&format!("{}.{:02}", cents * 2 / 100, cents * 2 % 100)))
        })
        .collect()
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// 8 rows per page, a budget of 500 ms, and pages that hold their rows for `holds` in turn.
fn scripted(holds: &[u64]) -> Result<Options> {
    Ok(Options {
        page_rows: PageRows::new(8)?,
        page_budget: PageBudget::new(500)?,
        page_clock: PageClock::Holds(holds.iter().copied().map(ms).collect()),
        ..Options::default()
    })
}

#[tokio::test]
async fn a_page_past_the_budget_commits_and_halves_the_next_pages() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    common::run(&executor, &path.shop(Shop::V1)?).await?;
    items(t.db(), T1, 15).await?;
    items(t.db(), T2, 7).await?;
    let v2 = path.shop(Shop::V2)?;
    // Every page holds its rows 501 ms, one past the budget, so none is ever calm.
    let outcome = executor.run(&v2, &[T1, T2], &scripted(&[501])?).await?;
    assert!(outcome.held.is_empty(), "an overrun never holds a tenant");
    let [one, two] = outcome.tenants.as_slice() else {
        panic!("both tenants moved: {:?}", outcome.tenants);
    };
    assert_eq!((one.tenant, two.tenant), (T1, T2));
    // T1: 8 rows, then 4, 2 and 1, each page committed; the last of one row cannot shrink.
    assert_eq!(one.recomputed, 15, "every row");
    assert_eq!(one.paging.pages, 4, "8, 4, 2 and 1 rows");
    assert_eq!(one.paging.overruns, 4);
    assert_eq!((one.paging.halvings, one.paging.growths), (0, 0));
    assert_eq!(one.paging.lock_retries, 0, "nothing was rolled back");
    // T2 starts again at 8 rows: its 7 fit one page.
    assert_eq!(two.recomputed, 7);
    assert_eq!((two.paging.pages, two.paging.overruns), (1, 1));
    assert_eq!(totals(t.db(), T1).await?, doubled(&prices(15)));
    assert_eq!(totals(t.db(), T2).await?, doubled(&prices(7)));
    assert!(
        rows(t.db(), T1, "zn_module_step", &["cursor"])
            .await?
            .is_empty(),
        "progress cleared"
    );
    Ok(())
}

#[tokio::test]
async fn a_page_within_the_budget_keeps_the_rows() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    common::run(&executor, &path.shop(Shop::V1)?).await?;
    items(t.db(), T1, 15).await?;
    let v2 = path.shop(Shop::V2)?;
    // Every page holds its rows exactly the budget: within it, but never calm.
    let outcome = executor.run(&v2, &[T1], &scripted(&[500])?).await?;
    let [one] = outcome.tenants.as_slice() else {
        panic!("the tenant moved: {:?}", outcome.tenants);
    };
    assert_eq!(one.recomputed, 15);
    let p = one.paging;
    assert_eq!((p.pages, p.overruns, p.growths), (2, 0, 0), "8 and 7 rows");
    assert_eq!(totals(t.db(), T1).await?, doubled(&prices(15)));
    Ok(())
}

#[tokio::test]
async fn calm_pages_grow_the_rows_back_to_the_configured_size() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    common::run(&executor, &path.shop(Shop::V1)?).await?;
    items(t.db(), T1, 40).await?;
    let v2 = path.shop(Shop::V2)?;
    // Two stalls, then calm pages: 8 and 4 rows overrun; four pages of 2 grow the rows to 4, four
    // pages of 4 grow them to 8, and the last page takes the 4 rows left.
    let outcome = executor.run(&v2, &[T1], &scripted(&[900, 900, 0])?).await?;
    let [one] = outcome.tenants.as_slice() else {
        panic!("the tenant moved: {:?}", outcome.tenants);
    };
    assert_eq!(one.recomputed, 40, "every row");
    let p = one.paging;
    assert_eq!((p.overruns, p.growths), (2, 2));
    assert_eq!(
        p.pages, 11,
        "8, 4, 2 x 4, 4 x 4, then 8 asked for the last 4"
    );
    assert_eq!(totals(t.db(), T1).await?, doubled(&prices(40)));
    Ok(())
}

#[tokio::test]
async fn a_compute_halving_after_an_overrun_is_a_ceiling_and_failed_tries_read_no_hold() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    common::run(&executor, &path.shop(Shop::V1)?).await?;
    // The fixture's compute loops on 77.77 on a page of more than two rows.
    let mut all = prices(8);
    all.push("77.77".to_owned());
    all.extend(prices(16).into_iter().skip(9));
    items_from(t.db(), &all).await?;
    let v2 = path.shop(Shop::V2)?;
    // Page 1 (8 rows) overruns: 4. Page 2 (4 rows, 77.77 among them) runs past the compute
    // deadline and is rolled back: the ceiling is 2. The next committed page reads the second
    // hold (a failed try reads none), overruns again and halves to 1; then calm pages grow the
    // rows back to the ceiling of 2, never to 4.
    let options = Options {
        compute: ComputeDeadline::new(200)?,
        ..scripted(&[501, 501, 0])?
    };
    let outcome = executor.run(&v2, &[T1], &options).await?;
    let [one] = outcome.tenants.as_slice() else {
        panic!("the tenant moved: {:?}", outcome.tenants);
    };
    assert_eq!(one.recomputed, 16, "every row");
    let p = one.paging;
    assert_eq!((p.halvings, p.overruns, p.growths), (1, 2, 1));
    // 8; 2 at the ceiling (overran: 1); four pages of 1; then 2 rows per page for the 2 left.
    assert_eq!(p.pages, 7, "{p:?}");
    assert_eq!(totals(t.db(), T1).await?, doubled(&all));
    Ok(())
}

/// Items of tenant 1 with these prices.
async fn items_from(db: &Db, prices: &[String]) -> Result<Vec<i64>> {
    priced(db, T1, prices).await
}

#[tokio::test]
async fn a_statement_past_the_page_bound_halves_the_page_and_one_row_runs_unbounded() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    common::run(&executor, &path.shop(Shop::V1)?).await?;
    items(t.db(), T1, 5).await?;
    // Every item write sleeps 50 ms per row: a page of more than one row runs past its statement
    // bound (the page lock wait plus the budget, 2 ms here) at its write, and is rolled back.
    let owner = Admin::connect(t.owner_url()).await?;
    owner
        .script(
            "CREATE FUNCTION slow_item_write() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN PERFORM pg_sleep(0.05); RETURN NEW; END $$; \
             CREATE TRIGGER slow_item_write BEFORE UPDATE ON shop_item \
             FOR EACH ROW EXECUTE FUNCTION slow_item_write()",
        )
        .await?;
    let v2 = path.shop(Shop::V2)?;
    let options = Options {
        page_rows: PageRows::new(8)?,
        page_budget: PageBudget::new(1)?,
        page_lock: PageLock::new(1)?,
        ..Options::default()
    };
    let outcome = executor.run(&v2, &[T1], &options).await?;
    let [one] = outcome.tenants.as_slice() else {
        panic!("the tenant moved: {:?}", outcome.tenants);
    };
    assert_eq!(one.recomputed, 5, "every row");
    let p = one.paging;
    assert_eq!(p.cancels, 3, "8, 4 and 2 rows cancelled: {p:?}");
    assert_eq!(p.pages, 5, "then one row per page, without the bound");
    assert_eq!(
        p.overruns, 5,
        "each slept past the 1 ms budget, and one row cannot shrink"
    );
    assert_eq!(totals(t.db(), T1).await?, doubled(&prices(5)));
    Ok(())
}
