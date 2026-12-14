//! The data half per tenant, as `zn_app`: role records follow the installed roles (created, relabelled,
//! soft-retired, never deleted), stored computes are recomputed when their definition changes (also
//! through a `children` path), and a recompute that failed part way resumes after its last committed
//! page.

mod common;

use common::{Result, Shop, T1, T2, database, dec, insert, int, rows, run, txt};
use zn_install::Options;
use zn_install::record;
use zn_sql::query::Value;

fn keys_and_labels(found: &[Vec<Option<Value>>]) -> Vec<(String, String)> {
    found
        .iter()
        .filter_map(|r| match r.as_slice() {
            [Some(Value::Text(k)), Some(Value::Text(l))] => Some((k.clone(), l.clone())),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn role_records_follow_the_installed_roles() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let first = run(&executor, &path.shop(Shop::V1)?).await?;
    for report in &first.tenants {
        assert_eq!(report.roles.created, ["people:admin", "shop:user"]);
    }
    for tenant in [T1, T2] {
        let found = rows(t.db(), tenant, "people_role", &["key", "label"]).await?;
        assert_eq!(
            keys_and_labels(&found),
            [
                ("people:admin".to_owned(), "Administrator".to_owned()),
                ("shop:user".to_owned(), "Shop user".to_owned())
            ]
        );
    }
    let second = run(&executor, &path.shop(Shop::V2)?).await?;
    let report = &second.tenants[0];
    assert_eq!(report.roles.created, ["shop:clerk"]);
    assert_eq!(report.roles.relabelled, ["shop:user"]);
    assert_eq!(report.roles.retired, Vec::<String>::new());

    let third = run(&executor, &path.shop(Shop::V3)?).await?;
    let report = &third.tenants[1];
    assert!(report.roles.created.is_empty() && report.roles.relabelled.is_empty());
    assert_eq!(
        report.roles.retired,
        ["shop:clerk"],
        "kept, granting nothing"
    );
    let found = rows(t.db(), T2, "people_role", &["key", "label"]).await?;
    assert_eq!(keys_and_labels(&found).len(), 3, "never deleted");
    assert!(third.registry.role("shop:clerk").is_none());
    Ok(())
}

#[tokio::test]
async fn stored_computes_are_recomputed_when_their_definition_changes() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    run(&executor, &path.shop(Shop::V1)?).await?;
    let price = |p: &str, q: i64| vec![Some(txt("thing")), Some(dec(p)), Some(int(q))];
    insert(
        t.db(),
        T1,
        "shop_item",
        &["name", "price", "qty"],
        vec![
            price("2.50", 3),
            price("1.10", 2),
            vec![Some(txt("free")), None, Some(int(1))],
        ],
    )
    .await?;
    insert(
        t.db(),
        T2,
        "shop_item",
        &["name", "price", "qty"],
        vec![price("4.00", 1)],
    )
    .await?;
    let orders = insert(
        t.db(),
        T1,
        "shop_order",
        &["number"],
        vec![vec![Some(txt("A"))], vec![Some(txt("B"))]],
    )
    .await?;
    let lines = vec![
        vec![Some(int(orders[0])), Some(dec("1.25"))],
        vec![Some(int(orders[0])), Some(dec("2.00"))],
        vec![Some(int(orders[1])), None],
    ];
    insert(t.db(), T1, "shop_line", &["order", "amount"], lines).await?;
    let totals = |found: Vec<Vec<Option<Value>>>| -> Vec<Option<Value>> {
        found.into_iter().map(|mut r| r.remove(0)).collect()
    };
    assert_eq!(
        totals(rows(t.db(), T1, "shop_item", &["total"]).await?),
        [None, None, None]
    );

    // V2 computes item totals with another function: every stored total is recomputed, per tenant.
    // Order totals are unchanged in V2 and stay as they were.
    let outcome = run(&executor, &path.shop(Shop::V2)?).await?;
    assert_eq!(
        outcome.tenants[0].recomputed, 2,
        "the item without a price stays null"
    );
    assert_eq!(outcome.tenants[1].recomputed, 1);
    assert_eq!(
        totals(rows(t.db(), T1, "shop_item", &["total"]).await?),
        [Some(dec("15.00")), Some(dec("4.40")), None]
    );
    assert_eq!(
        totals(rows(t.db(), T2, "shop_item", &["total"]).await?),
        [Some(dec("8.00"))]
    );
    assert_eq!(
        totals(rows(t.db(), T1, "shop_order", &["total"]).await?),
        [None, None]
    );

    // A new bundle (logic.sha256 changes) recomputes every stored compute, orders through their lines.
    let bundle = format!("{}\n// rebuilt\n", common::LOGIC);
    let mut manifest = common::shop(Shop::V2);
    manifest["logic"]["sha256"] =
        serde_json::json!(zn_install::bundle::sha256_hex(bundle.as_bytes()));
    path.write(&manifest, Some(&bundle), None)?;
    let outcome = run(&executor, &path.load()?).await?;
    assert_eq!(outcome.plan.steps.len(), 0, "no schema change");
    assert_eq!(outcome.ran, 0);
    assert_eq!(outcome.tenants[0].recomputed, 2, "only the orders changed");
    assert_eq!(
        totals(rows(t.db(), T1, "shop_order", &["total"]).await?),
        [Some(dec("3.25")), Some(dec("0.00"))]
    );
    let tx = t.db().begin(T1).await?;
    let installed = record::installed(&tx).await?;
    tx.rollback().await?;
    assert_eq!(
        installed["shop"].logic_sha256.as_deref(),
        Some(zn_install::bundle::sha256_hex(bundle.as_bytes()).as_str())
    );
    Ok(())
}

#[tokio::test]
async fn a_recompute_that_failed_resumes_after_its_last_page() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    run(&executor, &path.shop(Shop::V1)?).await?;
    let item = |p: &str| vec![Some(txt("thing")), Some(dec(p)), Some(int(1))];
    let ids = insert(
        t.db(),
        T1,
        "shop_item",
        &["name", "price", "qty"],
        vec![item("1.00"), item("2.00"), item("13.00"), item("4.00")],
    )
    .await?;
    let paged = Options {
        page_rows: zn_install::PageRows::new(1)?,
        ..Options::default()
    };
    let v2 = path.shop(Shop::V2)?;
    let failed = executor.run(&v2, &[T1], &paged).await;
    assert_eq!(failed.err().map(|e| e.code()), Some("ZN-M081"));
    let totals: Vec<Option<Value>> = rows(t.db(), T1, "shop_item", &["total"])
        .await?
        .into_iter()
        .map(|mut r| r.remove(0))
        .collect();
    assert_eq!(
        totals,
        [Some(dec("2.00")), Some(dec("4.00")), None, None],
        "pages before the failure stay"
    );
    let tx = t.db().begin(T1).await?;
    assert_eq!(
        record::installed(&tx).await?["shop"].version,
        "1.0.0",
        "not recorded yet"
    );
    tx.rollback().await?;
    let steps = rows(t.db(), T1, "zn_module_step", &["cursor"]).await?;
    assert_eq!(steps, [vec![Some(int(ids[1]))]]);

    // Fix the row and run again: it resumes at the failed row, never redoing the first two.
    let tx = t.db().begin(T1).await?;
    tx.update(&zn_sql::query::Update {
        tenant: T1,
        from: zn_sql::query::TableRef {
            table: zn_sql::Ident::new("shop_item")?,
            alias: zn_sql::Ident::new("i")?,
        },
        columns: vec![zn_sql::Ident::new("price")?, zn_sql::Ident::new("total")?],
        computed: Vec::new(),
        rows: vec![
            (ids[2], vec![Some(dec("3.00")), None]),
            (ids[0], vec![Some(dec("1.00")), Some(dec("9.99"))]),
        ],
        filter: zn_sql::query::Cond::True,
    })
    .await?;
    tx.commit().await?;
    let outcome = executor.run(&v2, &[T1], &paged).await?;
    assert_eq!(outcome.tenants[0].recomputed, 2);
    let totals: Vec<Option<Value>> = rows(t.db(), T1, "shop_item", &["total"])
        .await?
        .into_iter()
        .map(|mut r| r.remove(0))
        .collect();
    assert_eq!(
        totals,
        [
            Some(dec("9.99")),
            Some(dec("4.00")),
            Some(dec("6.00")),
            Some(dec("8.00"))
        ],
        "the first page was not redone"
    );
    assert!(
        rows(t.db(), T1, "zn_module_step", &["cursor"])
            .await?
            .is_empty(),
        "progress cleared"
    );
    let tx = t.db().begin(T1).await?;
    assert_eq!(record::installed(&tx).await?["shop"].version, "1.1.0");
    tx.rollback().await?;
    Ok(())
}

/// Module `bill`: invoice totals sum their lines' stored subtotals. `bill:invoice` sorts before
/// `bill:invoice_line`, the opposite of the order the two computes must run in.
fn bill(times: &str) -> serde_json::Value {
    let amount = |name: &str, id: u32| {
        serde_json::json!({"name": name, "stable_id": id, "label": "Amount", "help": "Amount",
               "type": {"kind": "decimal", "precision": 12, "scale": 2}})
    };
    let mut total = amount("total", 3);
    total["compute"] =
        serde_json::json!({"function": "sumLines", "depends": ["lines.subtotal"], "store": true});
    let mut subtotal = amount("subtotal", 4);
    subtotal["compute"] =
        serde_json::json!({"function": times, "depends": ["price", "qty"], "store": true});
    serde_json::json!({"format": 1,
        "module": {"name": "bill", "version": if times == "lineOnce" { "1.0.0" } else { "1.1.0" },
                   "framework": "^0.1", "label": "Bill", "summary": "Invoices"},
        "models": [
            {"id": "bill:invoice", "stable_id": 1, "label": "Invoice", "help": "An invoice", "fields": [
                {"name": "number", "stable_id": 1, "label": "Number", "help": "Number",
                 "type": {"kind": "string", "max": 20}, "required": true, "pii": false},
                {"name": "lines", "stable_id": 2, "label": "Lines", "help": "Lines",
                 "type": {"kind": "children", "target": "bill:invoice_line", "inverse": "invoice"}},
                total]},
            {"id": "bill:invoice_line", "stable_id": 2, "label": "Line", "help": "A line", "fields": [
                {"name": "invoice", "stable_id": 1, "label": "Invoice", "help": "Its invoice",
                 "type": {"kind": "ref", "target": "bill:invoice", "on_delete": "cascade"}, "required": true},
                amount("price", 2),
                {"name": "qty", "stable_id": 3, "label": "Quantity", "help": "How many", "type": {"kind": "int"}},
                subtotal]}],
        "logic": {"file": "dist/logic.js", "sha256": zn_install::bundle::sha256_hex(BILL.as_bytes()),
                  "exports": ["lineOnce", "lineTwice", "sumLines"],
                  "files": [{"path": "logic/invoice.ts", "line": 1}]}})
}

const BILL: &str = r#"function cents(s) { if (s === null) return null; const [w, f = ""] = s.split("."); return BigInt(w + (f + "00").slice(0, 2)); }
function text(v) { const d = v.toString().padStart(3, "0"); return d.slice(0, -2) + "." + d.slice(-2); }
function times(batch, k) {
  const price = batch.cols["price"], qty = batch.cols["qty"], subtotal = [];
  for (let i = 0; i < batch.length; i += 1) subtotal.push(price[i] === null ? null : text(cents(price[i]) * qty[i] * k));
  return { cols: { subtotal } };
}
export function lineOnce(batch) { return times(batch, 1n); }
export function lineTwice(batch) { return times(batch, 2n); }
export function sumLines(batch) {
  const lines = batch.cols["lines"], sub = lines.cols["subtotal"], total = [];
  for (let i = 0; i < batch.length; i += 1) {
    let sum = 0n;
    for (let j = lines.offsets[i]; j < lines.offsets[i + 1]; j += 1) if (sub[j] !== null) sum += cents(sub[j]);
    total.push(text(sum));
  }
  return { cols: { total } };
}
"#;

#[tokio::test]
async fn a_compute_reading_a_recomputed_field_runs_after_it() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let lock = common::empty_lock();
    path.write(&bill("lineOnce"), Some(BILL), Some(&lock))?;
    run(&executor, &path.load()?).await?;
    let invoices = insert(
        t.db(),
        T1,
        "bill_invoice",
        &["number"],
        vec![vec![Some(txt("A"))]],
    )
    .await?;
    let line = |p: &str, q: i64| vec![Some(int(invoices[0])), Some(dec(p)), Some(int(q))];
    insert(
        t.db(),
        T1,
        "bill_invoice_line",
        &["invoice", "price", "qty"],
        vec![line("1.50", 2), line("2.00", 1)],
    )
    .await?;

    // Only the subtotal's function changes; the invoice total reads it, so it is due too, and runs
    // after it although its model sorts first.
    path.write(&bill("lineTwice"), Some(BILL), Some(&lock))?;
    let outcome = run(&executor, &path.load()?).await?;
    assert_eq!(outcome.tenants[0].recomputed, 3);
    let subtotals = rows(t.db(), T1, "bill_invoice_line", &["subtotal"]).await?;
    assert_eq!(
        subtotals,
        [vec![Some(dec("6.00"))], vec![Some(dec("4.00"))]]
    );
    let totals = rows(t.db(), T1, "bill_invoice", &["total"]).await?;
    assert_eq!(totals, [vec![Some(dec("10.00"))]]);
    Ok(())
}

#[tokio::test]
async fn a_page_past_the_logic_deadline_stops_the_run_and_a_rerun_resumes_there() -> Result {
    // A compute gets the runtime's CPU deadline per call (`zn_runtime::Limits::cpu`, 1 s), one call
    // per page: a page whose call runs past it fails the run with ZN-M081 (logic.timeout), is not
    // tried again (only lost deadlocks and busy locks are) and holds no tenant; the pages before it
    // stay, and the tenants after it are not moved this run.
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    run(&executor, &path.shop(Shop::V1)?).await?;
    let item = |p: &str| vec![Some(txt("thing")), Some(dec(p)), Some(int(1))];
    let ids = insert(
        t.db(),
        T1,
        "shop_item",
        &["name", "price", "qty"],
        vec![item("1.00"), item("2.00"), item("99.99"), item("4.00")],
    )
    .await?;
    let paged = Options {
        page_rows: zn_install::PageRows::new(2)?,
        ..Options::default()
    };
    let v2 = path.shop(Shop::V2)?;
    let failed = executor.run(&v2, &[T1, T2], &paged).await;
    match failed {
        Err(zn_install::InstallError::Logic { error, .. }) => {
            assert_eq!(error.code.code(), "ZN-L601", "{error}");
        }
        other => panic!("expected ZN-M081 with logic.timeout, got {other:?}"),
    }
    let totals = async || -> Result<Vec<Option<Value>>> {
        Ok(rows(t.db(), T1, "shop_item", &["total"])
            .await?
            .into_iter()
            .map(|mut r| r.remove(0))
            .collect())
    };
    assert_eq!(
        totals().await?,
        [Some(dec("2.00")), Some(dec("4.00")), None, None],
        "the first page stays"
    );
    let steps = rows(t.db(), T1, "zn_module_step", &["cursor"]).await?;
    assert_eq!(steps, [vec![Some(int(ids[1]))]], "the cursor after it");
    let held = zn_install::held(t.db(), &[T1, T2]).await?;
    assert_eq!(held, Vec::<zn_install::Hold>::new(), "nobody held");
    for tenant in [T1, T2] {
        let tx = t.db().begin(tenant).await?;
        assert_eq!(record::installed(&tx).await?["shop"].version, "1.0.0");
        tx.rollback().await?;
    }

    // Fix the row and run again: it resumes at the page that timed out.
    let tx = t.db().begin(T1).await?;
    tx.update(&zn_sql::query::Update {
        tenant: T1,
        from: zn_sql::query::TableRef {
            table: zn_sql::Ident::new("shop_item")?,
            alias: zn_sql::Ident::new("i")?,
        },
        columns: vec![zn_sql::Ident::new("price")?],
        computed: Vec::new(),
        rows: vec![(ids[2], vec![Some(dec("3.00"))])],
        filter: zn_sql::query::Cond::True,
    })
    .await?;
    tx.commit().await?;
    let outcome = executor.run(&v2, &[T1, T2], &paged).await?;
    assert_eq!(outcome.tenants[0].recomputed, 2, "only the second page");
    assert_eq!(
        totals().await?,
        [
            Some(dec("2.00")),
            Some(dec("4.00")),
            Some(dec("6.00")),
            Some(dec("8.00"))
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_recompute_page_waits_for_an_edit_in_flight_and_computes_from_it() -> Result {
    // A rebuilt bundle recomputes the item total (no schema change, which would wait for the edit's
    // table lock first). The stored total already holds what it computes from the committed price,
    // so a page that read without locking would write nothing and keep that total while an edit in
    // flight changes the price under it. The page locks its rows instead: it waits for the edit
    // (and with one try and a 300 ms lock bound fails with 55P03), then computes from the edit.
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    run(&executor, &path.shop(Shop::V1)?).await?;
    let ids = insert(
        t.db(),
        T1,
        "shop_item",
        &["name", "price", "qty", "total"],
        vec![vec![
            Some(txt("thing")),
            Some(dec("1.00")),
            Some(int(1)),
            Some(dec("1.00")),
        ]],
    )
    .await?;
    let mut impatient_pool = zn_sql::DbConfig::install(t.app_url());
    impatient_pool.write.lock = std::time::Duration::from_millis(300);
    let impatient = zn_install::Executor::new(
        t.owner_url(),
        common::app_role()?,
        zn_sql::Db::connect(&impatient_pool).await?,
    );
    let holder = t.db().begin(T1).await?;
    holder
        .update(&zn_sql::query::Update {
            tenant: T1,
            from: zn_sql::query::TableRef {
                table: zn_sql::Ident::new("shop_item")?,
                alias: zn_sql::Ident::new("i")?,
            },
            columns: vec![zn_sql::Ident::new("price")?],
            computed: Vec::new(),
            rows: vec![(ids[0], vec![Some(dec("3.00"))])],
            filter: zn_sql::query::Cond::True,
        })
        .await?;
    let bundle = format!("{}\n// rebuilt\n", common::LOGIC);
    let mut manifest = common::shop(Shop::V1);
    manifest["logic"]["sha256"] =
        serde_json::json!(zn_install::bundle::sha256_hex(bundle.as_bytes()));
    path.write(&manifest, Some(&bundle), None)?;
    let rebuilt = path.load()?;
    let once = Options {
        retry: zn_install::Retry {
            attempts: 1,
            ..zn_install::Retry::DEFAULT
        },
        ..Options::default()
    };
    match impatient.run(&rebuilt, &[T1], &once).await {
        Err(zn_install::InstallError::Db { step, error }) => {
            assert_eq!(error.sqlstate(), Some("55P03"), "{step}: {error}");
            assert_eq!(step, "reading shop:item");
        }
        other => panic!("expected the page to wait for the edit, got {other:?}"),
    }
    let patient = Options {
        retry: zn_install::Retry {
            attempts: 30,
            first_delay: std::time::Duration::from_millis(50),
            max_delay: std::time::Duration::from_millis(200),
        },
        ..Options::default()
    };
    let release = async {
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        holder.commit().await
    };
    let (ran, released) = tokio::join!(impatient.run(&rebuilt, &[T1], &patient), release);
    released?;
    assert_eq!(ran?.tenants[0].recomputed, 1);
    assert_eq!(
        rows(t.db(), T1, "shop_item", &["price", "total"]).await?,
        [vec![Some(dec("3.00")), Some(dec("3.00"))]],
        "computed from the committed edit"
    );
    Ok(())
}
