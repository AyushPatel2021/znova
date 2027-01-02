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
    write_of(dir, "till", entity, records)
}

/// [`write`] for a model of `module`.
fn write_of(dir: &Path, module: &str, entity: &str, records: &Json) -> Result {
    std::fs::create_dir_all(dir.join("data"))?;
    let body = json!({"format": 1, "model": format!("{module}:{entity}"), "records": records});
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
/// another currency than the bill (the SDK's `mixCheck`, whose code starts the text). Every currency
/// here has two decimals, so that is the cut; the bill's currency comes with the decimals it reads.
const TOTAL: &str = r#"export function totalOf(batch) {
  const charges = batch.cols["charges"], own = batch.cols["currency"].cols["id"], total = [];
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

/// [`TOTAL`] as a release built before the check: it adds up any currency, and one more, so a value
/// recomputed by [`TOTAL`] reads apart from one that was kept.
fn unchecked() -> String {
    TOTAL
        .lines()
        .filter(|l| !l.contains("ZN-H871"))
        .map(|l| l.replace("let sum = 0", "let sum = 1"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// [`till`] at `version` with bills of charges; with a `total` bundle, a stored formula sums a
/// bill's charges. `shipped`: also ships bill `b1` in euro with charge `c1` of that amount and `c2`
/// of 100.
fn bill_path(
    path: &common::ModulePath,
    version: &str,
    total: Option<&str>,
    shipped: Option<&str>,
) -> Result<Vec<Module>> {
    let mut module = till();
    module["module"]["version"] = json!(version);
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
    if total.is_some() {
        fields.push(
            json!({"name": "total", "stable_id": 3, "label": "Total", "help": "The sum",
            "type": {"kind": "money", "currency": "currency"}, "readonly": true,
            "compute": {"function": "totalOf", "store": true,
                "depends": ["charges.amount", "charges.currency", "currency",
                            "currency.decimals"],
                "formula": {"op": "round", "args": [{"op": "sum", "path": "charges",
                                                     "of": {"field": "amount"}}],
                            "scale": "currency"}}}),
        );
    }
    models.push(
        json!({"id": "till:bill", "stable_id": 3, "label": "Bill", "help": "Charges",
                       "fields": fields}),
    );
    if let Some(total) = total {
        module["logic"] = json!({"file": "dist/logic.js",
                                 "sha256": zn_install::bundle::sha256_hex(total.as_bytes()),
                                 "exports": ["totalOf"],
                                 "files": [{"path": "models/bill.ts", "line": 1}]});
    }
    let dir = path.write(&module, total, Some(&empty_lock()))?;
    write(
        &dir,
        "currency",
        &json!([{"key": "eur", "values": {"code": "EUR", "decimals": 2}},
                {"key": "usd", "values": {"code": "USD", "decimals": 2}}]),
    )?;
    if let Some(amount) = shipped {
        let euro = json!({"$key": "till.eur"});
        let bill = json!({"$key": "till.b1"});
        write(
            &dir,
            "bill",
            &json!([{"key": "b1", "values": {"currency": euro}}]),
        )?;
        write(
            &dir,
            "charge",
            &json!([
                {"key": "c1", "values": {"currency": euro, "amount": amount, "bill": bill}},
                {"key": "c2", "values": {"currency": euro, "amount": "100", "bill": bill}}]),
        )?;
    }
    path.load()
}

/// The ids of `table`'s rows in `tenant`, in order.
async fn ids(db: &Db, tenant: TenantId, table: &str) -> Result<Vec<i64>> {
    Ok(rows(db, tenant, table, &["id"])
        .await?
        .iter()
        .filter_map(|r| match r.first() {
            Some(Some(Value::Int(id))) => Some(*id),
            _ => None,
        })
        .collect())
}

/// Puts `charges` of `tenant` in `currency`, as the tenant's own edit.
async fn recur(db: &Db, tenant: TenantId, table: &str, charges: &[i64], currency: i64) -> Result {
    let tx = db.begin(tenant).await?;
    tx.update(&Update {
        tenant,
        from: TableRef {
            table: Ident::new(table)?,
            alias: Ident::new("t")?,
        },
        columns: vec![Ident::new("currency")?],
        computed: Vec::new(),
        rows: charges
            .iter()
            .map(|&id| (id, vec![Some(Value::Int(currency))]))
            .collect(),
        filter: Cond::True,
        old: Vec::new(),
        money: Vec::new(),
    })
    .await?;
    tx.commit().await?;
    Ok(())
}

/// `n` bills in euro in `tenant`, each over two charges of 100, the second one in dollars for the
/// bills at `mixed`; returns the bills' ids and their second charges'.
async fn billed(
    db: &Db,
    tenant: TenantId,
    outcome: &zn_install::Outcome,
    n: usize,
    mixed: &[usize],
) -> Result<(Vec<i64>, Vec<i64>)> {
    let money = ids(db, tenant, &table(outcome, "till:currency")?).await?;
    let (euro, dollar) = (Value::Int(money[0]), Value::Int(money[1]));
    let bills = table(outcome, "till:bill")?;
    let rows = vec![vec![Some(euro.clone())]; n];
    let bills = common::insert(db, tenant, &bills, &["currency"], rows).await?;
    let mut charges = Vec::new();
    for (i, &bill) in bills.iter().enumerate() {
        for currency in [&euro, if mixed.contains(&i) { &dollar } else { &euro }] {
            charges.push(vec![
                Some(currency.clone()),
                Some(common::dec("100.00")),
                Some(Value::Int(bill)),
            ]);
        }
    }
    let columns = ["currency", "amount", "bill"];
    let table = table(outcome, "till:charge")?;
    let charges = common::insert(db, tenant, &table, &columns, charges).await?;
    let second = charges.iter().skip(1).step_by(2).copied().collect();
    Ok((bills, second))
}

/// What the run did to `tenant`, which it moved.
fn moved(outcome: &zn_install::Outcome, tenant: TenantId) -> Result<&zn_install::TenantReport> {
    let report = outcome.tenants.iter().find(|t| t.tenant == tenant);
    Ok(report.ok_or("the tenant did not move")?)
}

/// The one total the run kept for `tenant`: its records.
fn kept(outcome: &zn_install::Outcome, tenant: TenantId) -> Result<(u64, Vec<i64>)> {
    match moved(outcome, tenant)?
        .mixed
        .iter()
        .collect::<Vec<_>>()
        .as_slice()
    {
        [("till:bill", "total", r)] => Ok((r.count, r.first.clone())),
        other => Err(format!("{other:?}").into()),
    }
}

/// `tenant`'s recompute pages, and their tries that were rolled back (halved or a busy lock).
fn tries(outcome: &zn_install::Outcome, tenant: TenantId) -> Result<(u64, u64, u64)> {
    let p = moved(outcome, tenant)?.paging;
    Ok((p.pages, p.halvings, p.lock_retries))
}

#[tokio::test]
async fn a_new_mixed_total_holds_its_tenant_by_its_record_and_the_others_upgrade() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let tenants = [T1, T2];
    let first = bill_path(&path, "1.0.0", None, None)?;
    let outcome = executor.run(&first, &tenants, &Options::default()).await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    let bills = table(&outcome, "till:bill")?;
    let (first, second) = billed(t.db(), T1, &outcome, 9, &[5, 7]).await?;
    billed(t.db(), T2, &outcome, 9, &[]).await?;
    let next = bill_path(&path, "1.1.0", Some(TOTAL), None)?;
    let outcome = executor.run(&next, &tenants, &Options::default()).await?;
    // Only the first tenant is held, and the hold names the one bill; the other one serves.
    let [held] = outcome.held.as_slice() else {
        return Err(format!("expected one hold, got {:?}", outcome.held).into());
    };
    assert_eq!((held.tenant, held.code.as_str()), (T1, "ZN-M160"));
    let row = format!("till:bill row {}: ", first[5]);
    for part in [row.as_str(), "ZN-H871", "one currency"] {
        assert!(held.message.contains(part), "{part}: {}", held.message);
    }
    assert_eq!(column(t.db(), T2, &bills, "total").await?, ["200.00"; 9]);
    // The query of the ZN-M160 row (docs/error-codes.md) lists every such bill, as the owner.
    let owner = Admin::connect(t.owner_url()).await?;
    let charges = table(&outcome, "till:charge")?;
    owner
        .script(&format!(
            "SELECT set_config('zn.tenant_id', '1', false); \
             DO $check$ DECLARE found bigint[]; BEGIN \
               found := ARRAY(SELECT o.id FROM {bills} o \
                 JOIN {charges} l ON l.tenant_id = o.tenant_id AND l.\"bill\" = o.id \
                 WHERE o.tenant_id = 1 AND l.currency <> o.currency GROUP BY o.id ORDER BY o.id); \
               IF found <> ARRAY[{}, {}]::bigint[] THEN RAISE EXCEPTION 'found %', found; END IF; \
             END $check$;",
            first[5], first[7]
        ))
        .await?;
    // One currency on the first tenant's charges, and the next run moves it.
    let euro = ids(t.db(), T1, &table(&outcome, "till:currency")?).await?[0];
    let mixed = [second[5], second[7]];
    recur(t.db(), T1, &charges, &mixed, euro).await?;
    let outcome = executor.run(&next, &tenants, &Options::default()).await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    assert_eq!(column(t.db(), T1, &bills, "total").await?, ["200.00"; 9]);
    Ok(())
}

#[tokio::test]
async fn a_mixed_total_the_tenant_had_keeps_its_value_and_holds_nobody() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let first = bill_path(&path, "1.0.0", None, None)?;
    let outcome = executor.run(&first, &[T1, T2], &Options::default()).await?;
    let bills = table(&outcome, "till:bill")?;
    // Twelve of forty mix: the first, the last, neighbours and some far apart.
    let mixed = [0, 3, 4, 5, 6, 7, 8, 9, 20, 21, 33, 39];
    let (all, _) = billed(t.db(), T1, &outcome, 40, &mixed).await?;
    let old = bill_path(&path, "1.1.0", Some(&unchecked()), None)?;
    let outcome = executor.run(&old, &[T1, T2], &Options::default()).await?;
    assert!(
        outcome.tenants.iter().all(|t| t.mixed.is_empty()),
        "nothing checked them"
    );
    assert_eq!(column(t.db(), T1, &bills, "total").await?, ["201.00"; 40]);
    // The release whose bundle checks: every other total is recomputed, those twelve stay.
    let next = bill_path(&path, "1.2.0", Some(TOTAL), None)?;
    let options = Options {
        page_rows: zn_install::PageRows::new(16)?,
        ..Options::default()
    };
    let outcome = executor.run(&next, &[T1, T2], &options).await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    let want: Vec<i64> = mixed.iter().map(|&i| all[i]).collect();
    assert_eq!(kept(&outcome, T1)?, (12, want[..10].to_vec()));
    let totals = column(t.db(), T1, &bills, "total").await?;
    for (i, total) in totals.iter().enumerate() {
        let want = if mixed.contains(&i) {
            "201.00"
        } else {
            "200.00"
        };
        assert_eq!(total, want, "bill {i}");
    }
    // They cost no page more: forty bills are three pages of sixteen, none of them tried again. A
    // second run does nothing.
    assert_eq!(tries(&outcome, T1)?, (3, 0, 0));
    let outcome = executor.run(&next, &[T1, T2], &options).await?;
    assert_eq!((outcome.skipped, outcome.tenants.len()), (2, 0));
    Ok(())
}

/// Puts the shipped charge `c2` in dollars, as the tenant's own edit; returns the bills' and the
/// charges' tables.
async fn c2_in_dollars(db: &Db, outcome: &zn_install::Outcome) -> Result<(String, String)> {
    let charges = table(outcome, "till:charge")?;
    let dollar = ids(db, T1, &table(outcome, "till:currency")?).await?[1];
    let second = ids(db, T1, &charges).await?[1];
    recur(db, T1, &charges, &[second], dollar).await?;
    Ok((table(outcome, "till:bill")?, charges))
}

#[tokio::test]
async fn shipped_data_that_reaches_a_mixed_total_keeps_the_value_it_had() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let first = bill_path(&path, "1.0.0", Some(TOTAL), Some("100"))?;
    let outcome = executor.run(&first, &[T1, T2], &Options::default()).await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    let (bills, charges) = c2_in_dollars(t.db(), &outcome).await?;
    assert_eq!(column(t.db(), T1, &bills, "total").await?, ["200.00"]);
    // The same logic, so no recompute is due: only the shipped amount reaches the total.
    let next = bill_path(&path, "1.0.1", Some(TOTAL), Some("150"))?;
    let outcome = executor.run(&next, &[T1, T2], &Options::default()).await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    let bill = ids(t.db(), T1, &bills).await?;
    assert_eq!(kept(&outcome, T1)?, (1, bill));
    assert_eq!(column(t.db(), T1, &bills, "total").await?, ["200.00"]);
    assert_eq!(
        column(t.db(), T1, &charges, "amount").await?,
        ["150.00", "100.00"]
    );
    Ok(())
}

#[tokio::test]
async fn shipped_data_that_reaches_a_new_mixed_total_holds_naming_its_record() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let first = bill_path(&path, "1.0.0", None, Some("100"))?;
    let outcome = executor.run(&first, &[T1, T2], &Options::default()).await?;
    let (bills, charges) = c2_in_dollars(t.db(), &outcome).await?;
    let next = bill_path(&path, "1.1.0", Some(TOTAL), Some("150"))?;
    let outcome = executor.run(&next, &[T1, T2], &Options::default()).await?;
    let [held] = outcome.held.as_slice() else {
        return Err(format!("expected one hold, got {:?}", outcome.held).into());
    };
    let row = format!("till:bill row {}: ", ids(t.db(), T1, &bills).await?[0]);
    assert_eq!(held.code, "ZN-M160");
    assert!(held.message.contains(&row), "{}", held.message);
    // Its recompute pass met it, after the data step, which judges only the records it creates:
    // what that step wrote stays, and the run after the fix moves the tenant.
    assert_eq!(
        column(t.db(), T1, &charges, "amount").await?,
        ["150.00", "100.00"]
    );
    let euro = ids(t.db(), T1, &table(&outcome, "till:currency")?).await?[0];
    let second = ids(t.db(), T1, &charges).await?[1];
    recur(t.db(), T1, &charges, &[second], euro).await?;
    let outcome = executor.run(&next, &[T1, T2], &Options::default()).await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    assert_eq!(column(t.db(), T1, &bills, "total").await?, ["250.00"]);
    Ok(())
}

#[tokio::test]
async fn a_tenant_whose_every_total_mixes_costs_no_transaction_more() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let first = bill_path(&path, "1.0.0", None, None)?;
    let outcome = executor.run(&first, &[T1, T2], &Options::default()).await?;
    let bills = table(&outcome, "till:bill")?;
    let (n, every) = (64, (0..64).collect::<Vec<_>>());
    let (all, _) = billed(t.db(), T1, &outcome, n, &every).await?;
    billed(t.db(), T2, &outcome, n, &[]).await?;
    let old = bill_path(&path, "1.1.0", Some(&unchecked()), None)?;
    executor.run(&old, &[T1, T2], &Options::default()).await?;
    let next = bill_path(&path, "1.2.0", Some(TOTAL), None)?;
    let options = Options {
        page_rows: zn_install::PageRows::new(16)?,
        ..Options::default()
    };
    let outcome = executor.run(&next, &[T1, T2], &options).await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    // Four pages of sixteen, whether every bill mixes or none does, and no try rolled back.
    assert_eq!(tries(&outcome, T1)?, (4, 0, 0));
    assert_eq!(tries(&outcome, T2)?, (4, 0, 0));
    assert_eq!(kept(&outcome, T1)?, (64, all[..10].to_vec()));
    assert_eq!(column(t.db(), T1, &bills, "total").await?, ["201.00"; 64]);
    assert_eq!(column(t.db(), T2, &bills, "total").await?, ["200.00"; 64]);
    Ok(())
}

/// [`bill_path`] with a second stored total over the same charges, `billed`, that checks them too.
fn two_totals(path: &common::ModulePath, version: &str) -> Result<Vec<Module>> {
    let both = format!("{TOTAL}{}", TOTAL.replace("total", "billed"));
    bill_path(path, version, Some(&both), None)?;
    let file = path.path().join("till/dist/manifest.json");
    let mut module: Json = serde_json::from_str(&std::fs::read_to_string(&file)?)?;
    module["logic"]["exports"] = json!(["billedOf", "totalOf"]);
    let fields = module["models"][2]["fields"]
        .as_array_mut()
        .ok_or("no fields")?;
    let mut second = fields.last().cloned().ok_or("no total")?;
    second["name"] = json!("billed");
    second["stable_id"] = json!(4);
    second["compute"]["function"] = json!("billedOf");
    fields.push(second);
    std::fs::write(&file, serde_json::to_string_pretty(&module)?)?;
    path.load()
}

#[tokio::test]
async fn a_hold_for_a_new_total_reads_the_older_one_again_once_the_rows_are_fixed() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let first = bill_path(&path, "1.0.0", None, None)?;
    let outcome = executor.run(&first, &[T1, T2], &Options::default()).await?;
    let (bills, charges) = (
        table(&outcome, "till:bill")?,
        table(&outcome, "till:charge")?,
    );
    let euro = ids(t.db(), T1, &table(&outcome, "till:currency")?).await?[0];
    let (all, second) = billed(t.db(), T1, &outcome, 6, &[2]).await?;
    let old = bill_path(&path, "1.1.0", Some(&unchecked()), None)?;
    executor.run(&old, &[T1, T2], &Options::default()).await?;
    // The older total passes with its mixed value kept, then the new one holds the tenant.
    let next = two_totals(&path, "1.2.0")?;
    let outcome = executor.run(&next, &[T1, T2], &Options::default()).await?;
    let [held] = outcome.held.as_slice() else {
        return Err(format!("expected one hold, got {:?}", outcome.held).into());
    };
    let row = format!("till:bill row {}: ", all[2]);
    assert!(held.message.contains(&row), "{}", held.message);
    let totals = column(t.db(), T1, &bills, "total").await?;
    assert_eq!(
        (totals[1].as_str(), totals[2].as_str()),
        ("200.00", "201.00"),
        "the older total's pass ended"
    );
    // The rows are fixed: the next run computes both, and nothing stays in two currencies unsaid.
    recur(t.db(), T1, &charges, &[second[2]], euro).await?;
    let outcome = executor.run(&next, &[T1, T2], &Options::default()).await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    let mixed = &moved(&outcome, T1)?.mixed;
    assert!(mixed.is_empty(), "{mixed:?}");
    for total in ["total", "billed"] {
        let values = column(t.db(), T1, &bills, total).await?;
        assert_eq!(values, ["200.00"; 6], "{total}");
    }
    Ok(())
}

/// [`till`] with bills named `model`, and module `fees` at `version`, whose extension of them
/// stores their `total` with the bundle `total`.
fn extended(
    path: &common::ModulePath,
    version: &str,
    model: &str,
    total: Option<&str>,
) -> Result<Vec<Module>> {
    bill_path(path, version, total, None)?;
    let file = path.path().join("till/dist/manifest.json");
    let text = std::fs::read_to_string(&file)?.replace("till:bill", model);
    let mut till: Json = serde_json::from_str(&text)?;
    let logic = till.as_object_mut().and_then(|m| m.remove("logic"));
    let mut fees = json!({"format": 1,
        "module": {"name": "fees", "version": version, "framework": "^0.1", "label": "Fees",
                   "summary": "Totals of bills", "depends": ["till"]}});
    if let Some(logic) = logic {
        let fields = till["models"][2]["fields"]
            .as_array_mut()
            .ok_or("no fields")?;
        let mut field = fields.pop().ok_or("no total")?;
        field["stable_id"] = json!(1);
        fees["logic"] = logic;
        fees["extensions"] = json!([{"target": model, "fields": [field]}]);
    }
    path.write(&till, None, Some(&empty_lock()))?;
    path.write(&fees, total, Some(&empty_lock()))?;
    path.load()
}

#[tokio::test]
async fn an_extension_s_mixed_total_is_kept_when_its_model_is_renamed() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let first = extended(&path, "1.0.0", "till:bill", None)?;
    let outcome = executor.run(&first, &[T1, T2], &Options::default()).await?;
    let (all, _) = billed(t.db(), T1, &outcome, 4, &[1]).await?;
    let old = extended(&path, "1.1.0", "till:bill", Some(&unchecked()))?;
    executor.run(&old, &[T1, T2], &Options::default()).await?;
    // One release renames the bills and checks their total: the tenant had it under the old name.
    let next = extended(&path, "1.2.0", "till:invoice", Some(TOTAL))?;
    let outcome = executor.run(&next, &[T1, T2], &Options::default()).await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    let kept: Vec<_> = moved(&outcome, T1)?.mixed.iter().collect();
    let [("till:invoice", "total", records)] = kept.as_slice() else {
        return Err(format!("{kept:?}").into());
    };
    assert_eq!((records.count, records.first.as_slice()), (1, &all[1..2]));
    let invoices = table(&outcome, "till:invoice")?;
    assert_eq!(
        column(t.db(), T1, &invoices, "total").await?,
        ["200.00", "201.00", "200.00", "200.00"]
    );
    Ok(())
}

/// [`TOTAL`] over a bill's charges and its extras.
const BOTH: &str = r#"export function totalOf(batch) {
  const own = batch.cols["currency"].cols["id"], total = [];
  for (let i = 0; i < batch.length; i += 1) {
    let sum = 0;
    for (const name of ["charges", "extras"]) {
      const rows = batch.cols[name];
      for (let j = rows.offsets[i]; j < rows.offsets[i + 1]; j += 1) {
        if (rows.cols["currency"][j] !== own[i]) throw new Error("ZN-H871: a row in another currency");
        sum += Number(rows.cols["amount"][j]);
      }
    }
    total.push(sum.toFixed(2));
  }
  return { cols: { total } };
}
"#;

/// [`bill_path`] shipping bills `b1` and `b2` in euro, each with two charges, all of 100 but `b1`'s
/// first of `amount`; and module `more`, whose extras (one a bill, of `amount`) its extension of
/// the bills adds to their `total`. Another `amount` reaches `b1` from the data of both modules and
/// `b2` from that of `more` alone.
fn two_shipping(path: &common::ModulePath, version: &str, amount: &str) -> Result<Vec<Module>> {
    bill_path(path, version, None, None)?;
    let till = path.path().join("till");
    let euro = json!({"$key": "till.eur"});
    let row = |key: &str, amount: &str, bill: &str| {
        json!({"key": key, "values": {"currency": euro, "amount": amount,
                                      "bill": {"$key": format!("till.{bill}")}}})
    };
    write(
        &till,
        "bill",
        &json!([{"key": "b1", "values": {"currency": euro}},
                {"key": "b2", "values": {"currency": euro}}]),
    )?;
    write(
        &till,
        "charge",
        &json!([
            row("c1", amount, "b1"),
            row("c2", "100", "b1"),
            row("d1", "100", "b2"),
            row("d2", "100", "b2")
        ]),
    )?;
    let sum = |path: &str| json!({"op": "sum", "path": path, "of": {"field": "amount"}});
    let more = json!({"format": 1,
        "module": {"name": "more", "version": version, "framework": "^0.1", "label": "More",
                   "summary": "Extras of bills", "depends": ["till"]},
        "models": [{"id": "more:extra", "stable_id": 1, "label": "Extra", "help": "An amount more",
            "fields": [
                {"name": "currency", "stable_id": 1, "label": "Currency", "help": "Its money",
                 "type": {"kind": "ref", "target": "till:currency"}, "required": true},
                {"name": "amount", "stable_id": 2, "label": "Amount", "help": "Billed",
                 "type": {"kind": "money", "currency": "currency"}},
                {"name": "bill", "stable_id": 3, "label": "Bill", "help": "Its bill",
                 "type": {"kind": "ref", "target": "till:bill"}}]}],
        "extensions": [{"target": "till:bill", "fields": [
            {"name": "extras", "stable_id": 1, "label": "Extras", "help": "Billed too",
             "type": {"kind": "children", "target": "more:extra", "inverse": "bill"}},
            {"name": "total", "stable_id": 2, "label": "Total", "help": "The sum",
             "type": {"kind": "money", "currency": "currency"}, "readonly": true,
             "compute": {"function": "totalOf", "store": true,
                 "depends": ["charges.amount", "extras.amount", "charges.currency",
                             "extras.currency", "currency", "currency.decimals"],
                 "formula": {"op": "round", "scale": "currency", "args": [
                     {"op": "add", "args": [sum("charges"), sum("extras")]}]}}}]}],
        "logic": {"file": "dist/logic.js",
                  "sha256": zn_install::bundle::sha256_hex(BOTH.as_bytes()),
                  "exports": ["totalOf"], "files": [{"path": "models/bill.ts", "line": 1}]}});
    let more = path.write(&more, Some(BOTH), Some(&empty_lock()))?;
    write_of(
        &more,
        "more",
        "extra",
        &json!([row("x1", amount, "b1"), row("x2", amount, "b2")]),
    )?;
    path.load()
}

/// The data of two modules reaches one total: a record both reach counts once, and one that a
/// single module reaches counts too.
#[tokio::test]
async fn the_data_of_two_modules_reaching_one_total_counts_every_record() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let first = two_shipping(&path, "1.0.0", "100")?;
    let options = Options::default();
    let outcome = executor.run(&first, &[T1, T2], &options).await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    let (bills, charges) = (
        table(&outcome, "till:bill")?,
        table(&outcome, "till:charge")?,
    );
    let dollar = ids(t.db(), T1, &table(&outcome, "till:currency")?).await?[1];
    let all = ids(t.db(), T1, &charges).await?;
    recur(t.db(), T1, &charges, &[all[1], all[3]], dollar).await?;
    let next = two_shipping(&path, "1.0.1", "150")?;
    let outcome = executor.run(&next, &[T1, T2], &options).await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    assert_eq!(kept(&outcome, T1)?, (2, ids(t.db(), T1, &bills).await?));
    assert_eq!(column(t.db(), T1, &bills, "total").await?, ["300.00"; 2]);
    // The other tenant's rows agree, so its totals show what the data of each module reached.
    assert_eq!(
        column(t.db(), T2, &bills, "total").await?,
        ["400.00", "350.00"]
    );
    Ok(())
}

/// A charge's currency as its bill's; every charge of these tests has one.
const FOLLOWS: &str = r#"export function currencyOf(batch) {
  const bill = batch.cols["bill"], currency = new BigInt64Array(batch.length);
  for (let i = 0; i < batch.length; i += 1) currency[i] = bill.cols["currency"][bill.offsets[i]];
  return { cols: { currency } };
}
"#;

/// [`bill_path`] shipping `amount`, whose total checks and whose charges compute their currency
/// from their bill.
fn following(path: &common::ModulePath, version: &str, amount: &str) -> Result<Vec<Module>> {
    let code = format!("{TOTAL}{FOLLOWS}");
    bill_path(path, version, Some(&code), Some(amount))?;
    let dir = path.path().join("till");
    let file = dir.join("dist/manifest.json");
    let mut module: Json = serde_json::from_str(&std::fs::read_to_string(&file)?)?;
    module["logic"]["exports"] = json!(["currencyOf", "totalOf"]);
    let currency = &mut module["models"][1]["fields"][0];
    currency["readonly"] = json!(true);
    currency["compute"] =
        json!({"function": "currencyOf", "store": true, "depends": ["bill.currency"]});
    std::fs::write(&file, serde_json::to_string_pretty(&module)?)?;
    let bill = json!({"$key": "till.b1"});
    let charge =
        |key: &str, amount: &str| json!({"key": key, "values": {"amount": amount, "bill": bill}});
    write(
        &dir,
        "charge",
        &json!([charge("c1", amount), charge("c2", "100")]),
    )?;
    path.load()
}

/// The data step meets a total whose rows mix, and a later pass of the same run computes those
/// rows' currencies so that they agree: an older total is computed then and no longer said to be
/// kept, and a new one holds nobody.
#[tokio::test]
async fn a_total_the_data_step_met_is_judged_again_after_its_rows_currencies() -> Result {
    for before in [Some(TOTAL), None] {
        let (t, executor) = database().await?;
        let path = common::ModulePath::new()?;
        let first = bill_path(&path, "1.0.0", before, Some("100"))?;
        let outcome = executor.run(&first, &[T1, T2], &Options::default()).await?;
        assert!(outcome.held.is_empty(), "{:?}", outcome.held);
        let (bills, charges) = c2_in_dollars(t.db(), &outcome).await?;
        let euro = ids(t.db(), T1, &table(&outcome, "till:currency")?).await?[0];
        let next = following(&path, "1.1.0", "150")?;
        let outcome = executor.run(&next, &[T1, T2], &Options::default()).await?;
        let had = before.is_some();
        assert!(outcome.held.is_empty(), "{had}: {:?}", outcome.held);
        let mixed = &moved(&outcome, T1)?.mixed;
        assert!(mixed.is_empty(), "{had}: {mixed:?}");
        assert_eq!(
            column(t.db(), T1, &bills, "total").await?,
            ["250.00"],
            "{had}"
        );
        let euro = euro.to_string();
        let currencies = column(t.db(), T1, &charges, "currency").await?;
        assert_eq!(currencies, [euro.clone(), euro], "{had}");
    }
    Ok(())
}

/// A page that mixes in part sends the four statements of one batch more (the bills, their
/// currencies, which charges each has, the charges), however many of its records mix.
#[tokio::test]
async fn a_page_that_mixes_in_part_sends_one_batch_more() -> Result {
    let mut sent = Vec::new();
    for mixed in [&[][..], &[1], &[0, 2, 5]] {
        let (t, executor) = database().await?;
        let path = common::ModulePath::new()?;
        let first = bill_path(&path, "1.0.0", None, None)?;
        let outcome = executor.run(&first, &[T1, T2], &Options::default()).await?;
        billed(t.db(), T1, &outcome, 6, mixed).await?;
        let old = bill_path(&path, "1.1.0", Some(&unchecked()), None)?;
        executor.run(&old, &[T1, T2], &Options::default()).await?;
        let next = bill_path(&path, "1.2.0", Some(TOTAL), None)?;
        let options = Options::default();
        let run = Box::pin(executor.run(&next, &[T1, T2], &options));
        let (outcome, counts) = zn_testkit::measure(run).await;
        let outcome = outcome?;
        assert_eq!(tries(&outcome, T1)?, (1, 0, 0));
        if !mixed.is_empty() {
            assert_eq!(kept(&outcome, T1)?.0, u64::try_from(mixed.len())?);
        }
        sent.push(counts.statements);
    }
    assert_eq!(sent[1..], [sent[0] + 4, sent[0] + 4], "{sent:?}");
    Ok(())
}
