//! A recompute page whose batch is over the logic input limit (`zn_runtime::Limits::input_bytes`;
//! docs/decisions.md sections 2.1 "Input budget" and 5 "Recompute pages"): the load refuses it while
//! it reads (`ZN-L612`), the page is rolled back and tried again at half its rows like a page past
//! the deadline, and a page of one row still over it holds only its tenant at once (`ZN-M130`
//! naming the row and the limit), since another try reads the same bytes. A page whose answer
//! memory refuses the read is halved the same way, and shipped records whose logic reads a batch
//! over the limit hold their tenant (`ZN-M089`) instead of stopping the run.
//!
//! The data steps' input limit is set per run (`Options::page_input_bytes`, a test switch) so a few
//! rows reach it. An item's batch (`price`, `qty`) takes 28 bytes per row with a 4-character price
//! (the price's 4 bytes and 16, the quantity's 8), plus 8 for the column names and a validity byte
//! per column and 8 rows: 38 bytes for one row, 66 for two, 122 for four, 234 for eight.

mod common;

use common::{Result, Shop, T1, T2, database, dec, insert, int, rows, txt};
use zn_install::{Hold, Options, PageRows};
use zn_sql::Db;
use zn_sql::query::{TenantId, Value};

async fn items(db: &Db, tenant: TenantId, prices: &[&str]) -> Result<Vec<i64>> {
    let all = prices
        .iter()
        .map(|p| vec![Some(txt("thing")), Some(dec(p)), Some(int(1))])
        .collect();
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

/// `rows` per page and an input limit of `bytes`.
fn limited(rows: u64, bytes: usize) -> Result<Options> {
    Ok(Options {
        page_rows: PageRows::new(rows)?,
        page_input_bytes: std::num::NonZeroUsize::new(bytes),
        ..Options::default()
    })
}

fn codes(holds: &[Hold]) -> Vec<(TenantId, &str)> {
    holds.iter().map(|h| (h.tenant, h.code.as_str())).collect()
}

#[tokio::test]
async fn a_page_over_the_input_limit_is_halved_until_it_fits_and_the_pass_finishes() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    common::run(&executor, &path.shop(Shop::V1)?).await?;
    let prices = [
        "1.00", "2.00", "3.00", "4.00", "5.00", "6.00", "7.00", "8.00",
    ];
    items(t.db(), T1, &prices).await?;
    // 8 rows and 4 rows pass 100 bytes while they are read (at their fourth row, 112 bytes); 2
    // rows fit (66), and the pass keeps 2 rows per page.
    let outcome = executor
        .run(&path.shop(Shop::V2)?, &[T1], &limited(8, 100)?)
        .await?;
    assert!(outcome.held.is_empty(), "nobody held: {:?}", outcome.held);
    let [one] = outcome.tenants.as_slice() else {
        panic!("T1 moved: {:?}", outcome.tenants);
    };
    assert_eq!(one.recomputed, 8);
    assert_eq!(one.paging.halvings, 2, "8 and 4 rows were over the limit");
    assert_eq!(one.paging.second_tries, 0);
    assert_eq!(one.paging.pages, 4, "then 2 rows per page for the pass");
    assert_eq!(
        totals(t.db(), T1).await?,
        decs(&[
            "2.00", "4.00", "6.00", "8.00", "10.00", "12.00", "14.00", "16.00"
        ])
    );
    Ok(())
}

#[tokio::test]
async fn a_batch_at_the_limit_passes_and_one_byte_over_it_is_halved() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    common::run(&executor, &path.shop(Shop::V1)?).await?;
    items(t.db(), T1, &["1.00", "2.00", "3.00", "4.00"]).await?;
    items(t.db(), T2, &["1.00", "2.00", "3.00", "4.00"]).await?;
    let v2 = path.shop(Shop::V2)?;
    // Exactly 66 bytes for a page of two: both pages fit.
    let at = executor.run(&v2, &[T1], &limited(2, 66)?).await?;
    let [one] = at.tenants.as_slice() else {
        panic!("T1 moved: {:?}", at.tenants);
    };
    assert_eq!((one.paging.halvings, one.paging.pages), (0, 2));
    // One byte less: the batch of two reads within it (56 bytes of values) but is over it once
    // built, so the page is halved and one row per page fits (38).
    let under = executor.run(&v2, &[T2], &limited(2, 65)?).await?;
    let [two] = under.tenants.as_slice() else {
        panic!("T2 moved: {:?}", under.tenants);
    };
    assert_eq!((two.paging.halvings, two.paging.pages), (1, 4));
    for tenant in [T1, T2] {
        assert_eq!(
            totals(t.db(), tenant).await?,
            decs(&["2.00", "4.00", "6.00", "8.00"])
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_row_over_the_input_limit_alone_holds_its_tenant_at_once_naming_the_row_and_limit()
-> Result {
    // T1's third row has a 13-character price: alone it takes 47 bytes, over 40, while every other
    // row alone fits (38). Pages of 4 and 2 are halved, the page of that row holds T1 without a
    // second try; T2 is moved in the same run.
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    common::run(&executor, &path.shop(Shop::V1)?).await?;
    let ids = items(t.db(), T1, &["1.00", "2.00", "1234567890.00", "4.00"]).await?;
    items(t.db(), T2, &["5.00"]).await?;
    let outcome = executor
        .run(&path.shop(Shop::V2)?, &[T1, T2], &limited(4, 40)?)
        .await?;
    assert_eq!(codes(&outcome.held), [(T1, "ZN-M130")]);
    let message = &outcome.held[0].message;
    assert!(
        message.starts_with(&format!(
            "ZN-M130: recomputing shop itemDouble on shop:item row {}: the call reads a batch \
             over the logic input limit or its answer memory even on a page of one row (ZN-L612 \
             logic.input_budget: the records read for the call hold at least 47 bytes, over the \
             input limit of 40 bytes",
            ids[2]
        )),
        "{message}"
    );
    assert!(message.ends_with("read less through its depends, then run the install again"));
    let moved: Vec<TenantId> = outcome.tenants.iter().map(|r| r.tenant).collect();
    assert_eq!(moved, [T2], "the tenant after the held one is moved");
    assert_eq!(totals(t.db(), T2).await?, decs(&["10.00"]));
    // The rows before the held one were committed in pages of one.
    let kept = totals(t.db(), T1).await?;
    assert_eq!(kept[..2], decs(&["2.00", "4.00"])[..]);
    Ok(())
}

#[tokio::test]
async fn a_page_whose_answer_memory_refuses_the_read_is_halved_like_one_over_the_input_limit()
-> Result {
    // A pool whose answer memory holds 6 permits (64 KiB each, a tenant at most half, 192 KiB): the
    // load of a page of 4,000 items (far within the input limit) needs more, which the memory
    // refuses (ZN-S335), while a halved page fits.
    let (t, _) = database().await?;
    let mut config = zn_sql::DbConfig::install(t.app_url());
    config.answer_bytes = zn_sql::db::MIN_ANSWER_BYTES;
    config.answer_memory = 6 * zn_sql::db::PERMIT;
    let db = Db::connect(&config).await?;
    let executor = zn_install::Executor::new(t.owner_url(), common::app_role()?, db.clone());
    let path = common::ModulePath::new()?;
    common::run(&executor, &path.shop(Shop::V1)?).await?;
    let all = (0..4_000)
        .map(|_| vec![Some(txt("thing")), Some(dec("1.00")), Some(int(1))])
        .collect();
    insert(t.db(), T1, "shop_item", &["name", "price", "qty"], all).await?;
    let outcome = executor
        .run(&path.shop(Shop::V2)?, &[T1], &limited(4_000, 32 << 20)?)
        .await?;
    assert!(outcome.held.is_empty(), "nobody held: {:?}", outcome.held);
    let [one] = outcome.tenants.as_slice() else {
        panic!("T1 moved: {:?}", outcome.tenants);
    };
    assert_eq!(one.recomputed, 4_000);
    assert!(one.paging.halvings >= 1, "{:?}", one.paging);
    assert!(
        totals(t.db(), T1)
            .await?
            .iter()
            .all(|v| *v == Some(dec("2.00"))),
        "every total is computed"
    );
    Ok(())
}

#[tokio::test]
async fn shipped_records_whose_logic_reads_over_the_input_limit_hold_their_tenant() -> Result {
    // Module `base` ships 155 currencies, whose logic constraints read them in one batch: far over
    // 1,024 bytes. The constraint pass halves its page until it fits (docs/decisions.md 2.2
    // "Settle pages"), so both tenants move.
    let modules = zn_install::load_path(&[
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../modules")
    ])?;
    let (_halved, halving) = database().await?;
    let outcome = halving
        .run(&modules, &[T1, T2], &limited(2_000, 1_024)?)
        .await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    assert_eq!(outcome.tenants.len(), 2);
    for moved in &outcome.tenants {
        assert!(moved.data.halvings > 0, "{:?}", moved.data);
    }
    // Under 64 bytes even one currency reads over the limit: each tenant is held (its records
    // rolled back) and the run stops nobody else; the next run with the default limit moves them.
    let (t, executor) = database().await?;
    let outcome = executor
        .run(&modules, &[T1, T2], &limited(2_000, 64)?)
        .await?;
    assert_eq!(codes(&outcome.held), [(T1, "ZN-M089"), (T2, "ZN-M089")]);
    for h in &outcome.held {
        assert!(
            h.message.starts_with(
                "ZN-M089: the shipped records of base break logic constraints or read over the \
                 logic input limit\n"
            ),
            "{}",
            h.message
        );
        assert!(
            h.message.contains(
                "ZN-L612 logic.input_budget: the records read for the call hold at least"
            ) && h.message.contains("over the input limit of 64 bytes"),
            "{}",
            h.message
        );
    }
    assert_eq!(outcome.tenants, []);
    let tx = t.db().begin(T1).await?;
    let loaded = zn_install::shipped::store::read(&tx).await?;
    tx.rollback().await?;
    assert_eq!(loaded.len(), 0, "the module's records rolled back");
    let again = executor
        .run(&modules, &[T1, T2], &Options::default())
        .await?;
    assert!(again.held.is_empty(), "{:?}", again.held);
    assert_eq!(again.tenants.len(), 2);
    Ok(())
}
