//! Money in a tenant's data half against Postgres 18, as `zn_app` (docs/decisions.md 7.20 parts 4
//! and 15): shipped amounts are fitted to their currency's decimals in the writing statement (one
//! that does not fit holds the tenant, `ZN-M090`), shipped data never changes an existing
//! currency's decimals (`ZN-H877`, logged; the record keeps its own), and the stored-values step
//! re-cuts amounts stored before the fit check that carry only zeros past their decimals, page by
//! page, counts the others and keeps them, touches no version, resumes after a stop and sends
//! nothing for a registry without money.

mod common;

use std::num::NonZeroU32;
use std::path::Path;
use std::time::Duration;

use common::{Result, T1, T2, database, empty_lock, rows};
use serde_json::{Value as Json, json};
use zn_install::money::{Recuts, Step, recut};
use zn_install::{InstallError, Module, Options, Retry};
use zn_sql::admin::Admin;
use zn_sql::query::{Cond, TableRef, TenantId, Update, Value};
use zn_sql::{Db, Ident};

/// Module `till`: currencies (the currency capability) and charges (an amount in a currency).
fn till() -> Json {
    json!({"format": 1,
        "module": {"name": "till", "version": "1.0.0", "framework": "^0.1", "label": "Till",
                   "summary": "Charges in currencies"},
        "models": [
            {"id": "till:currency", "stable_id": 1, "label": "Currency", "help": "Money",
             "capabilities": {"currency": {"code": "code", "decimals": "decimals"}},
             "fields": [
                {"name": "code", "stable_id": 1, "label": "Code", "help": "ISO code",
                 "type": {"kind": "string", "max": 3}, "required": true, "pii": false},
                {"name": "decimals", "stable_id": 2, "label": "Decimals", "help": "Digits kept",
                 "type": {"kind": "int"}, "required": true, "default": 2}],
             "constraints": [{"kind": "unique", "name": "code_unique", "fields": ["code"],
                              "message": "Once"}]},
            {"id": "till:charge", "stable_id": 2, "label": "Charge", "help": "An amount",
             "fields": [
                {"name": "currency", "stable_id": 1, "label": "Currency", "help": "Its money",
                 "type": {"kind": "ref", "target": "till:currency"}, "required": true},
                {"name": "amount", "stable_id": 2, "label": "Amount", "help": "Charged",
                 "type": {"kind": "money", "currency": "currency"}}]}]})
}

fn write(dir: &Path, entity: &str, records: &Json) -> Result {
    std::fs::create_dir_all(dir.join("data"))?;
    let body = json!({"format": 1, "model": format!("till:{entity}"), "records": records});
    std::fs::write(
        dir.join("data").join(format!("{entity}.json")),
        body.to_string(),
    )?;
    Ok(())
}

/// Writes `till` shipping currency EUR at `decimals` and charge `c1` of `amount`; loads it.
fn till_path(path: &common::ModulePath, decimals: i64, amount: &str) -> Result<Vec<Module>> {
    let dir = path.write(&till(), None, Some(&empty_lock()))?;
    write(
        &dir,
        "currency",
        &json!([{"key": "eur", "values": {"code": "EUR", "decimals": decimals}}]),
    )?;
    write(
        &dir,
        "charge",
        &json!([{"key": "c1", "values": {"currency": {"$key": "till.eur"}, "amount": amount}}]),
    )?;
    path.load()
}

fn table(outcome: &zn_install::Outcome, model: &str) -> Result<String> {
    Ok(outcome
        .registry
        .model(model)
        .ok_or("no model")?
        .table
        .as_str()
        .to_owned())
}

/// The `column` of every row of `table` in `tenant`, in id order, as text.
async fn column(db: &Db, tenant: TenantId, table: &str, column: &str) -> Result<Vec<String>> {
    Ok(rows(db, tenant, table, &[column])
        .await?
        .into_iter()
        .map(|r| match r.first() {
            Some(Some(Value::Decimal(d) | Value::Text(d))) => d.clone(),
            Some(Some(Value::Int(i))) => i.to_string(),
            other => format!("{other:?}"),
        })
        .collect())
}

#[tokio::test]
async fn shipped_amounts_are_fitted_and_shipped_decimals_never_change_a_currency() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let modules = till_path(&path, 2, "1.5")?;
    let outcome = executor.run(&modules, &[T1], &Options::default()).await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    let (currencies, charges) = (
        table(&outcome, "till:currency")?,
        table(&outcome, "till:charge")?,
    );
    assert_eq!(column(t.db(), T1, &charges, "amount").await?, ["1.50"]);
    // A new shipment of the euro at three decimals leaves the tenant's two, counted as kept; the
    // new amount is fitted to the two it keeps.
    let modules = till_path(&path, 3, "2.5")?;
    let outcome = executor.run(&modules, &[T1], &Options::default()).await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    assert_eq!(outcome.tenants[0].data.kept, 1, "{:?}", outcome.tenants);
    assert_eq!(column(t.db(), T1, &currencies, "decimals").await?, ["2"]);
    assert_eq!(column(t.db(), T1, &charges, "amount").await?, ["2.50"]);
    // An amount with a digit past them holds the tenant; nothing of it is written.
    let modules = till_path(&path, 2, "2.555")?;
    let outcome = executor.run(&modules, &[T1], &Options::default()).await?;
    let [held] = outcome.held.as_slice() else {
        return Err(format!("expected one hold, got {:?}", outcome.held).into());
    };
    assert_eq!((held.tenant, held.code.as_str()), (T1, "ZN-M090"));
    assert!(!held.message.contains("2.555"), "{}", held.message);
    assert_eq!(column(t.db(), T1, &charges, "amount").await?, ["2.50"]);
    Ok(())
}

/// The step's settings for a test: `rows` per page, a short lock wait, one try.
fn step<'a>(db: &'a Db, outcome: &'a zn_install::Outcome, rows: u32) -> Result<Step<'a>> {
    Ok(Step {
        db,
        registry: &outcome.registry,
        rows: NonZeroU32::new(rows).ok_or("no rows")?,
        page_lock: Duration::from_millis(200),
        page_statement: Duration::from_secs(60),
        retry: Retry {
            attempts: 1,
            ..Retry::DEFAULT
        },
    })
}

/// 10,000 charges in `tenant` written past the fit check, by the owner: every hundredth at three
/// decimals that do not fit (`1.234`), every other tenth already fitting (`1.50`), the other 9,000
/// carrying a zero past two (`1.500`); all at version 1.
async fn unfitted(owner: &Admin, tenant: TenantId, charges: &str, currency: i64) -> Result {
    owner
        .script(&format!(
            "SELECT set_config('zn.tenant_id', '{t}', false); \
             INSERT INTO \"{charges}\" (tenant_id, currency, amount) \
             SELECT {t}, {currency}, CASE WHEN g % 100 = 0 THEN 1.234 WHEN g % 10 = 0 THEN 1.50 \
                                      ELSE 1.500 END \
             FROM generate_series(1, 10000) g",
            t = tenant.0
        ))
        .await?;
    Ok(())
}

/// How many of `tenant`'s charges hold each of `1.500`, `1.50` and `1.234` as stored (scale kept),
/// the shipped one left out.
async fn stored(db: &Db, tenant: TenantId, charges: &str) -> Result<(usize, usize, usize)> {
    let all = column(db, tenant, charges, "amount").await?;
    let n = |text: &str| all.iter().skip(1).filter(|a| a.as_str() == text).count();
    Ok((n("1.500"), n("1.50"), n("1.234")))
}

#[tokio::test]
async fn the_stored_values_step_recuts_zeros_counts_the_rest_and_resumes() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let modules = till_path(&path, 2, "1.5")?;
    let outcome = executor
        .run(&modules, &[T1, T2], &Options::default())
        .await?;
    let charges = table(&outcome, "till:charge")?;
    let owner = Admin::connect(t.owner_url()).await?;
    let eur = |tenant| {
        zn_install::shipped::record_id(t.db(), &outcome.registry, tenant, "till:currency", "eur")
    };
    let (e1, e2) = (
        eur(T1).await?.ok_or("no euro")?,
        eur(T2).await?.ok_or("no euro")?,
    );
    unfitted(&owner, T1, &charges, e1).await?;
    unfitted(&owner, T2, &charges, e2).await?;
    let marks = rows(t.db(), T1, &charges, &["version", "updated_at"]).await?;
    // A row of the third page is held by another transaction: the step stops there, after the
    // first two pages committed their re-cuts.
    let tx = t.db().begin(T1).await?;
    tx.update(&Update {
        tenant: T1,
        from: TableRef {
            table: Ident::new(&charges)?,
            alias: Ident::new("t")?,
        },
        columns: vec![Ident::new("updated_by")?],
        computed: Vec::new(),
        rows: vec![(2_500, vec![None])],
        filter: Cond::True,
        old: Vec::new(),
        money: Vec::new(),
    })
    .await?;
    // The busy row stops the step, so the tenant's data half, for this run (decisions 7.20 part 15).
    let stopped = recut(&step(t.db(), &outcome, 1_000)?, T1).await;
    assert_eq!(
        stopped.as_ref().map_err(InstallError::code).err(),
        Some("ZN-M080"),
        "{stopped:?}"
    );
    tx.rollback().await?;
    // The two pages (ids up to 2,001: the shipped charge is id 1) hold 1,800 re-cut values.
    assert_eq!(
        stored(t.db(), T1, &charges).await?,
        (9_000 - 1_800, 900 + 1_800, 100)
    );
    // Run again, it reads every page from the start: the re-cut ones fit and change nothing, the
    // rest are re-cut, the hundred that do not fit are counted and kept.
    let (done, sent) = zn_sql::meter::measure(recut(&step(t.db(), &outcome, 1_000)?, T1)).await;
    let done = done?;
    assert_eq!(
        done,
        Recuts {
            pages: 11,
            rows: 10_001,
            recut: 9_000 - 1_800,
            unfit: vec![("till:charge".to_owned(), "amount".to_owned(), 100)],
        }
    );
    // One page statement per page, in its own transaction: three round trips each (the opening
    // with its lock wait and statement bound, the page, the commit). Paid on every data-half run of
    // the tenant until #876 removes the step (decisions 7.20 part 15).
    assert_eq!(
        (sent.round_trips, sent.statements),
        (11 * 3, 11 * 4),
        "{sent}"
    );
    assert_eq!(stored(t.db(), T1, &charges).await?, (0, 9_900, 100));
    // No version or update time moved, and the other tenant was not touched.
    assert_eq!(
        rows(t.db(), T1, &charges, &["version", "updated_at"]).await?,
        marks
    );
    assert_eq!(stored(t.db(), T2, &charges).await?, (9_000, 900, 100));
    // A second run re-cuts nothing and still counts the hundred, at the same cost: the step does
    // not know it ran (no record of it without a framework migration).
    let (again, sent) = zn_sql::meter::measure(recut(&step(t.db(), &outcome, 1_000)?, T1)).await;
    let again = again?;
    assert_eq!((again.pages, again.recut, again.unfit.len()), (11, 0, 1));
    assert_eq!(
        (sent.round_trips, sent.statements),
        (11 * 3, 11 * 4),
        "{sent}"
    );
    Ok(())
}

#[tokio::test]
async fn the_stored_values_step_sends_nothing_without_money() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let modules = path.shop(common::Shop::V1)?;
    let outcome = executor.run(&modules, &[T1], &Options::default()).await?;
    let (done, sent) = zn_sql::meter::measure(recut(&step(t.db(), &outcome, 1_000)?, T1)).await;
    assert_eq!(done?, Recuts::default());
    assert_eq!(sent.statements, 0, "{sent}");
    Ok(())
}

// ── a shipped currency switch re-fits computed money after the settle's recomputes (#940) ──

/// The bundle of [`fee_till`]: `feeOf`, a charge's fee, 10.5 when its note is `cents`, else 17.
const FEE: &str = r#"export function feeOf(batch) {
  const note = batch.cols["note"], fee = [];
  for (let i = 0; i < batch.length; i += 1) fee.push(note[i] === "cents" ? "10.5" : "17");
  return { cols: { fee } };
}
"#;

/// [`till`] with a charge's `note` and `fee`, money in its currency computed by `feeOf` from its
/// currency and note: its depends reach the currency, so a switch always recomputes it.
fn fee_till() -> Json {
    let mut module = till();
    let fields = module["models"][1]["fields"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("no fields"));
    fields.push(
        json!({"name": "note", "stable_id": 3, "label": "Note", "help": "Which fee",
                       "type": {"kind": "text"}, "pii": false}),
    );
    fields.push(
        json!({"name": "fee", "stable_id": 4, "label": "Fee", "help": "By the note",
                       "type": {"kind": "money", "currency": "currency"}, "readonly": true,
                       "compute": {"function": "feeOf", "depends": ["currency", "note"],
                                   "store": true}}),
    );
    module["logic"] = json!({"file": "dist/logic.js",
                             "sha256": zn_install::bundle::sha256_hex(FEE.as_bytes()),
                             "exports": ["feeOf"],
                             "files": [{"path": "logic/charge.ts", "line": 1}]});
    module
}

/// Writes [`fee_till`] shipping EUR (2 decimals) and JPY (none), and charges `c1` (note `whole`,
/// fee 17) and `c2` (note `cents`, fee 10.5) in the currencies `currencies` names; loads it.
fn fee_path(path: &common::ModulePath, currencies: [&str; 2]) -> Result<Vec<Module>> {
    let dir = path.write(&fee_till(), Some(FEE), Some(&empty_lock()))?;
    write(
        &dir,
        "currency",
        &json!([{"key": "eur", "values": {"code": "EUR", "decimals": 2}},
                {"key": "jpy", "values": {"code": "JPY", "decimals": 0}}]),
    )?;
    let charge = |key: &str, currency: &str, note: &str| {
        json!({"key": key, "values": {"currency": {"$key": format!("till.{currency}")},
                                      "amount": "1", "note": note}})
    };
    write(
        &dir,
        "charge",
        &json!([
            charge("c1", currencies[0], "whole"),
            charge("c2", currencies[1], "cents")
        ]),
    )?;
    path.load()
}

#[tokio::test]
async fn a_shipped_currency_switch_refits_computed_money_after_the_recomputes() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let outcome = executor
        .run(
            &fee_path(&path, ["eur", "eur"])?,
            &[T1],
            &Options::default(),
        )
        .await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    let charges = table(&outcome, "till:charge")?;
    assert_eq!(
        column(t.db(), T1, &charges, "fee").await?,
        ["17.00", "10.50"]
    );
    let eur = column(t.db(), T1, &charges, "currency").await?[0].clone();
    // c1 moves to the yen: the update leaves its fee out of the statement, the settle recomputes
    // it to the 17 it holds, writing nothing, and the re-fit after the recomputes stores it as 17.
    let outcome = executor
        .run(
            &fee_path(&path, ["jpy", "eur"])?,
            &[T1],
            &Options::default(),
        )
        .await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    assert_eq!(column(t.db(), T1, &charges, "fee").await?, ["17", "10.50"]);
    let moved = column(t.db(), T1, &charges, "currency").await?;
    assert_ne!(moved[0], eur, "c1 is in the yen");
    // c2 too: its fee stays 10.50, which the yen never fits, so the re-fit refuses it and holds
    // the tenant (`ZN-M160`); nothing of the run is written.
    let outcome = executor
        .run(
            &fee_path(&path, ["jpy", "jpy"])?,
            &[T1],
            &Options::default(),
        )
        .await?;
    let [held] = outcome.held.as_slice() else {
        return Err(format!("expected one hold, got {:?}", outcome.held).into());
    };
    assert_eq!(
        (held.tenant, held.code.as_str()),
        (T1, "ZN-M160"),
        "{held:?}"
    );
    assert_eq!(column(t.db(), T1, &charges, "fee").await?, ["17", "10.50"]);
    assert_eq!(column(t.db(), T1, &charges, "currency").await?, moved);
    Ok(())
}

// ── A total over two currencies met by a recompute (docs/decisions.md 7.20 part 5) | #996 ──

/// A bill's total as a module's bundle computes it: the sum of its charges, refused when one is in
/// another currency than the bill (the SDK's `mixCheck`, whose code starts the text).
const TOTAL: &str = r#"export function totalOf(batch) {
  const charges = batch.cols["charges"], own = batch.cols["currency"], total = [];
  for (let i = 0; i < batch.length; i += 1) {
    let sum = 0;
    for (let j = charges.offsets[i]; j < charges.offsets[i + 1]; j += 1) {
      if (charges.cols["currency"][j] !== own[i]) throw new Error("ZN-H871: charges holds money in another currency than the record");
      sum += Number(charges.cols["amount"][j]);
    }
    total.push(sum.toFixed(2));
  }
  return { cols: { total } };
}
"#;

/// [`till`] with bills of charges; with `total`, a stored formula sums a bill's charges.
fn bill_path(path: &common::ModulePath, total: bool) -> Result<Vec<Module>> {
    let mut module = till();
    module["module"]["version"] = json!(if total { "1.1.0" } else { "1.0.0" });
    let models = module["models"].as_array_mut().ok_or("no models")?;
    models[1]["fields"].as_array_mut().ok_or("no fields")?.push(
        json!({"name": "bill", "stable_id": 3, "label": "Bill", "help": "Its bill",
               "type": {"kind": "ref", "target": "till:bill"}}),
    );
    let mut fields = vec![
        json!({"name": "currency", "stable_id": 1, "label": "Currency", "help": "Its money",
               "type": {"kind": "ref", "target": "till:currency"}, "required": true}),
        json!({"name": "charges", "stable_id": 2, "label": "Charges", "help": "Billed",
               "type": {"kind": "children", "target": "till:charge", "inverse": "bill"}}),
    ];
    if total {
        fields.push(
            json!({"name": "total", "stable_id": 3, "label": "Total", "help": "The sum",
            "type": {"kind": "money", "currency": "currency"}, "readonly": true,
            "compute": {"function": "totalOf", "store": true,
                "depends": ["charges.amount", "charges.currency", "currency"],
                "formula": {"op": "round", "args": [{"op": "sum", "path": "charges",
                                                     "of": {"field": "amount"}}], "scale": 2}}}),
        );
    }
    models.push(
        json!({"id": "till:bill", "stable_id": 3, "label": "Bill", "help": "Charges",
                       "fields": fields}),
    );
    if total {
        module["logic"] = json!({"file": "dist/logic.js",
                                 "sha256": zn_install::bundle::sha256_hex(TOTAL.as_bytes()),
                                 "exports": ["totalOf"],
                                 "files": [{"path": "models/bill.ts", "line": 1}]});
    }
    let dir = path.write(&module, total.then_some(TOTAL), Some(&empty_lock()))?;
    write(
        &dir,
        "currency",
        &json!([{"key": "eur", "values": {"code": "EUR", "decimals": 2}},
                {"key": "usd", "values": {"code": "USD", "decimals": 2}}]),
    )?;
    path.load()
}

#[tokio::test]
async fn a_mixed_total_holds_its_tenant_and_the_others_upgrade() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let tenants = [T1, T2];
    let outcome = executor
        .run(&bill_path(&path, false)?, &tenants, &Options::default())
        .await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    let (currencies, bills, charges) = (
        table(&outcome, "till:currency")?,
        table(&outcome, "till:bill")?,
        table(&outcome, "till:charge")?,
    );
    // Each tenant has one bill in euro over two charges; the first tenant's second one is in dollars.
    for (tenant, second) in [(T1, 1), (T2, 0)] {
        let ids = rows(t.db(), tenant, &currencies, &["id"]).await?;
        let id = |i: usize| ids[i][0].clone();
        let bill = vec![vec![id(0)]];
        let bill = common::insert(t.db(), tenant, &bills, &["currency"], bill).await?[0];
        let charge = |currency: usize| {
            vec![
                id(currency),
                Some(common::dec("100.00")),
                Some(Value::Int(bill)),
            ]
        };
        let columns = ["currency", "amount", "bill"];
        let both = vec![charge(0), charge(second)];
        common::insert(t.db(), tenant, &charges, &columns, both).await?;
    }
    let outcome = executor
        .run(&bill_path(&path, true)?, &tenants, &Options::default())
        .await?;
    // Only the first tenant is held, by the bill's rows; the run went on and the other one serves.
    let [held] = outcome.held.as_slice() else {
        return Err(format!("expected one hold, got {:?}", outcome.held).into());
    };
    assert_eq!((held.tenant, held.code.as_str()), (T1, "ZN-M160"));
    for part in ["till:bill rows ", "ZN-H871", "one currency"] {
        assert!(held.message.contains(part), "{part}: {}", held.message);
    }
    assert_eq!(column(t.db(), T2, &bills, "total").await?, ["200.00"]);
    // One currency on the first tenant's charges, and the next run moves it.
    let euro = rows(t.db(), T1, &currencies, &["id"]).await?[0][0].clone();
    let tx = t.db().begin(T1).await?;
    let mut all = Vec::new();
    for row in rows(t.db(), T1, &charges, &["id"]).await? {
        if let Some(Some(Value::Int(id))) = row.first() {
            all.push((*id, vec![euro.clone()]));
        }
    }
    tx.update(&Update {
        tenant: T1,
        from: TableRef {
            table: Ident::new(&charges)?,
            alias: Ident::new("t")?,
        },
        columns: vec![Ident::new("currency")?],
        computed: Vec::new(),
        rows: all,
        filter: Cond::True,
        old: Vec::new(),
        money: Vec::new(),
    })
    .await?;
    tx.commit().await?;
    let outcome = executor
        .run(&bill_path(&path, true)?, &tenants, &Options::default())
        .await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    assert_eq!(column(t.db(), T1, &bills, "total").await?, ["200.00"]);
    Ok(())
}
