//! The recompute page budget (`ZN_INSTALL_PAGE_BUDGET_MS`, docs/decisions.md section 5 "Recompute
//! pages"), against Postgres 18 as `zn_app`: a page that holds its rows past the budget, from its
//! locking read to its commit, keeps what it did and the next page asks for half the rows it held,
//! which stay halved for the rest of the pass while the next tenant starts again at the configured
//! rows; a page within the budget, at it included, changes nothing. Every row is still recomputed.
//!
//! The pages are timed by a counter clock (`PageClock::Steps`: each page holds its rows exactly one
//! step), so which page overruns is decided by the test, never by how fast the machine is.

mod common;

use std::time::Duration;

use common::{Result, Shop, T1, T2, database, dec, insert, int, rows, txt};
use zn_install::{Options, PageBudget, PageClock, PageRows};
use zn_sql::Db;
use zn_sql::query::{TenantId, Value};

/// `n` items of `tenant` priced 1.10, 2.10, ... (never the fixture's refused 13.00)
async fn items(db: &Db, tenant: TenantId, n: u32) -> Result<Vec<i64>> {
    let all = (1..=n)
        .map(|i| {
            vec![
                Some(txt("thing")),
                Some(dec(&format!("{i}.10"))),
                Some(int(1)),
            ]
        })
        .collect();
    insert(db, tenant, "shop_item", &["name", "price", "qty"], all).await
}

/// The stored totals of `tenant`'s items, in id order: twice the price at `Shop::V2`.
async fn totals(db: &Db, tenant: TenantId) -> Result<Vec<Option<Value>>> {
    Ok(rows(db, tenant, "shop_item", &["total"])
        .await?
        .into_iter()
        .map(|mut r| r.remove(0))
        .collect())
}

fn doubled(n: u32) -> Vec<Option<Value>> {
    (1..=n)
        .map(|i| Some(dec(&format!("{}.20", 2 * i))))
        .collect()
}

/// 8 rows per page, a budget of 500 ms, and pages that each hold their rows `held`.
fn timed(held: Duration) -> Result<Options> {
    Ok(Options {
        page_rows: PageRows::new(8)?,
        page_budget: PageBudget::new(500)?,
        page_clock: PageClock::Steps(held),
        ..Options::default()
    })
}

#[tokio::test]
async fn a_page_past_the_budget_commits_and_halves_the_next_pages_for_the_pass() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    common::run(&executor, &path.shop(Shop::V1)?).await?;
    items(t.db(), T1, 15).await?;
    items(t.db(), T2, 7).await?;
    let v2 = path.shop(Shop::V2)?;
    // Every page holds its rows 501 ms, one past the budget.
    let outcome = executor
        .run(&v2, &[T1, T2], &timed(Duration::from_millis(501))?)
        .await?;
    assert!(outcome.held.is_empty(), "an overrun never holds a tenant");
    let [one, two] = outcome.tenants.as_slice() else {
        panic!("both tenants moved: {:?}", outcome.tenants);
    };
    assert_eq!((one.tenant, two.tenant), (T1, T2));
    // T1: 8 rows, then 4, 2 and 1, each page committed; the last of one row cannot shrink.
    assert_eq!(one.recomputed, 15, "every row");
    assert_eq!(one.paging.pages, 4, "8, 4, 2 and 1 rows");
    assert_eq!(one.paging.overruns, 4);
    assert_eq!(one.paging.halvings, 0, "no compute ran past its deadline");
    assert_eq!(one.paging.lock_retries, 0, "nothing was rolled back");
    // T2 starts again at 8 rows: its 7 fit one page.
    assert_eq!(two.recomputed, 7);
    assert_eq!((two.paging.pages, two.paging.overruns), (1, 1));
    assert_eq!(totals(t.db(), T1).await?, doubled(15));
    assert_eq!(totals(t.db(), T2).await?, doubled(7));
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
    // Every page holds its rows exactly the budget.
    let outcome = executor
        .run(&v2, &[T1], &timed(Duration::from_millis(500))?)
        .await?;
    let [one] = outcome.tenants.as_slice() else {
        panic!("the tenant moved: {:?}", outcome.tenants);
    };
    assert_eq!(one.recomputed, 15);
    assert_eq!(
        (one.paging.pages, one.paging.overruns),
        (2, 0),
        "8 and 7 rows"
    );
    assert_eq!(totals(t.db(), T1).await?, doubled(15));
    Ok(())
}
