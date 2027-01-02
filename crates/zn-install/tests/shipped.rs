//! Shipped data against Postgres 18, as `zn_app`: module `base` loads its reference data into every
//! tenant; an upgrade writes a changed shipment only where the tenant left the field as shipped,
//! creates new keys, retires vanished ones and never recreates what a tenant deleted; `demo/` loads
//! only when asked; the principal model is refused before anything is applied; a logic constraint
//! (run in `QuickJS`) or a unique value the tenant already holds holds that tenant only, and the next
//! run after the fix releases it.

mod common;

use std::path::{Path, PathBuf};

use common::{Result, T1, T2, database, empty_lock, int, people, rows, run, txt};
use serde_json::{Value as Json, json};
use zn_engine::registry::Storage;
use zn_install::shipped::{Loaded, record_id};
use zn_install::{Module, Options};
use zn_sql::query::{TableRef, TenantId, Update, Value};
use zn_sql::{Db, Ident};

fn modules_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../modules")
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

#[tokio::test]
async fn base_ships_its_reference_data_to_every_tenant_once() -> Result {
    let (t, executor) = database().await?;
    let modules = zn_install::load_path(&[modules_dir()])?;
    let outcome = run(&executor, &modules).await?;
    for report in &outcome.tenants {
        assert_eq!(report.data.created, 155 + 249 + 50 + 6 + 29, "{report:?}");
    }
    let currencies = table(&outcome, "base:currency")?;
    let countries = table(&outcome, "base:country")?;
    for tenant in [T1, T2] {
        assert_eq!(rows(t.db(), tenant, &currencies, &["id"]).await?.len(), 155);
        assert_eq!(rows(t.db(), tenant, &countries, &["id"]).await?.len(), 249);
    }
    // A country's currency is the tenant's own currency record.
    let eur = record_id(t.db(), &outcome.registry, T2, "base:currency", "eur").await?;
    let be = record_id(t.db(), &outcome.registry, T2, "base:country", "be").await?;
    let found = rows(t.db(), T2, &countries, &["id", "code", "currency"]).await?;
    let belgium = found
        .iter()
        .find(|r| r.get(1) == Some(&Some(txt("BE"))))
        .ok_or("no BE")?;
    assert_eq!(belgium.first().cloned().flatten(), be.map(Value::Int));
    assert_eq!(belgium.get(2).cloned().flatten(), eur.map(Value::Int));
    assert_eq!(
        record_id(t.db(), &outcome.registry, T2, "base:currency", "xyz").await?,
        None
    );
    // Nothing changed: the second run writes nothing.
    let again = run(&executor, &modules).await?;
    for report in &again.tenants {
        assert_eq!(report.data, Loaded::default());
    }
    Ok(())
}

/// Module `atlas`: currencies (unique `code`), countries (a currency), zones (countries).
fn atlas() -> Json {
    let text = |name: &str, id: u32, required: bool| {
        json!({"name": name, "stable_id": id, "label": "Text", "help": "Text",
               "type": {"kind": "string", "max": 40}, "required": required, "pii": false})
    };
    json!({"format": 1,
        "module": {"name": "atlas", "version": "1.0.0", "framework": "^0.1", "label": "Atlas",
                   "summary": "Places and money"},
        "models": [
            {"id": "atlas:currency", "stable_id": 1, "label": "Currency", "help": "Money",
             "fields": [text("code", 1, true), text("name", 2, true),
                {"name": "decimals", "stable_id": 3, "label": "Decimals", "help": "Digits",
                 "type": {"kind": "int"}, "required": true, "default": 2}],
             "constraints": [{"kind": "unique", "name": "code_unique", "fields": ["code"],
                              "message": "Once"}]},
            {"id": "atlas:country", "stable_id": 2, "label": "Country", "help": "A country",
             "fields": [text("name", 1, true),
                {"name": "currency", "stable_id": 2, "label": "Currency", "help": "Its money",
                 "type": {"kind": "ref", "target": "atlas:currency"}}]},
            {"id": "atlas:zone", "stable_id": 3, "label": "Zone", "help": "Countries together",
             "fields": [text("name", 1, true),
                {"name": "countries", "stable_id": 2, "label": "Countries", "help": "In it",
                 "type": {"kind": "ref_many", "target": "atlas:country"}}]}]})
}

fn write(dir: &Path, kind: &str, entity: &str, records: &Json) -> Result {
    std::fs::create_dir_all(dir.join(kind))?;
    let body = json!({"format": 1, "model": format!("atlas:{entity}"), "records": records});
    std::fs::write(
        dir.join(kind).join(format!("{entity}.json")),
        body.to_string(),
    )?;
    Ok(())
}

fn currencies(eur: &str, usd: &str, extra: Option<(&str, &str)>) -> Json {
    let mut list = vec![
        json!({"key": "eur", "values": {"code": "EUR", "name": eur}}),
        json!({"key": "usd", "values": {"code": "USD", "name": usd}}),
        json!({"key": "gbp", "values": {"code": "GBP", "name": "Pound"}}),
    ];
    if let Some((key, code)) = extra {
        list.push(json!({"key": key, "values": {"code": code, "name": code}}));
    }
    Json::Array(list)
}

/// Writes atlas with `currency` records, two countries and a zone; returns the loaded modules.
fn atlas_path(path: &common::ModulePath, currency: &Json) -> Result<Vec<Module>> {
    let dir = path.write(&atlas(), None, Some(&empty_lock()))?;
    write(&dir, "data", "currency", currency)?;
    write(
        &dir,
        "data",
        "country",
        &json!([{"key": "be", "values": {"name": "Belgium", "currency": {"$key": "atlas.eur"}}},
                {"key": "us", "values": {"name": "United States", "currency": {"$key": "atlas.usd"}}}]),
    )?;
    write(
        &dir,
        "demo",
        "zone",
        &json!([{"key": "north", "values": {"name": "North", "countries": [{"$key": "atlas.be"}]}}]),
    )?;
    path.load()
}

async fn currency(db: &Db, outcome: &zn_install::Outcome, key: &str) -> Result<i64> {
    record_id(db, &outcome.registry, T1, "atlas:currency", key)
        .await?
        .ok_or_else(|| format!("no {key}").into())
}

async fn set_text(
    db: &Db,
    tenant: TenantId,
    table: &str,
    id: i64,
    column: &str,
    value: &str,
) -> Result {
    let tx = db.begin(tenant).await?;
    tx.update(&Update {
        tenant,
        from: TableRef {
            table: Ident::new(table)?,
            alias: Ident::new("t")?,
        },
        columns: vec![Ident::new(column)?],
        computed: Vec::new(),
        rows: vec![(id, vec![Some(txt(value))])],
        filter: zn_sql::query::Cond::True,
        old: Vec::new(),
        money: Vec::new(),
    })
    .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn an_upgrade_writes_only_what_the_tenant_left_as_shipped() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let modules = atlas_path(&path, &currencies("Euro", "Dollar", None))?;
    let outcome = executor.run(&modules, &[T1], &Options::default()).await?;
    assert_eq!(
        outcome.tenants[0].data.created, 5,
        "demo/ waits for the flag"
    );
    let money = table(&outcome, "atlas:currency")?;
    let (eur, usd, gbp) = (
        currency(t.db(), &outcome, "eur").await?,
        currency(t.db(), &outcome, "usd").await?,
        currency(t.db(), &outcome, "gbp").await?,
    );
    // The tenant renames the euro, and deletes the pound.
    set_text(t.db(), T1, &money, eur, "name", "Our euro").await?;
    let tx = t.db().begin(T1).await?;
    tx.delete(&zn_sql::query::Delete {
        tenant: T1,
        from: TableRef {
            table: Ident::new(&money)?,
            alias: Ident::new("t")?,
        },
        ids: vec![gbp],
        filter: zn_sql::query::Cond::True,
    })
    .await?;
    tx.commit().await?;
    // The next release renames both, drops the pound's key... and ships a new currency.
    let next = Json::Array(
        currencies("Euro (EU)", "US dollar", Some(("chf", "CHF")))
            .as_array()
            .ok_or("list")?
            .iter()
            .filter(|r| r["key"] != "gbp")
            .cloned()
            .collect(),
    );
    let modules = atlas_path(&path, &next)?;
    let report = executor
        .run(&modules, &[T1], &Options::default())
        .await?
        .tenants[0]
        .data;
    assert_eq!(
        report,
        Loaded {
            created: 1,
            updated: 1,
            kept: 1,
            skipped: 0,
            retired: 1,
            waiting: 0,
            halvings: 0
        }
    );
    let chf = currency(t.db(), &outcome, "chf").await?;
    let names = rows(t.db(), T1, &money, &["id", "name", "version"]).await?;
    assert_eq!(
        names,
        [
            vec![Some(int(eur)), Some(txt("Our euro")), Some(int(1))],
            vec![Some(int(usd)), Some(txt("US dollar")), Some(int(2))],
            vec![Some(int(chf)), Some(txt("CHF")), Some(int(1))],
        ],
        "the tenant's name stays, the untouched one follows the shipment, the pound stays deleted"
    );
    assert_eq!(
        record_id(t.db(), &outcome.registry, T1, "atlas:currency", "gbp").await?,
        None
    );
    demo_loads_on_request(t.db(), &executor, &modules).await
}

#[tokio::test]
async fn a_unique_value_one_tenant_already_holds_holds_only_that_tenant() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let modules = atlas_path(&path, &currencies("Euro", "Dollar", None))?;
    let outcome = executor
        .run(&modules, &[T1, T2], &Options::default())
        .await?;
    let money = table(&outcome, "atlas:currency")?;
    let franc = common::insert(
        t.db(),
        T1,
        &money,
        &["code", "name", "decimals"],
        vec![vec![Some(txt("CHF")), Some(txt("Franc")), Some(int(2))]],
    )
    .await?;
    // The next release ships the franc: T1 already has one by hand, T2 does not.
    let modules = atlas_path(&path, &currencies("Euro", "Dollar", Some(("chf", "CHF"))))?;
    let outcome = executor
        .run(&modules, &[T1, T2], &Options::default())
        .await?;
    let [held] = outcome.held.as_slice() else {
        return Err(format!("expected one hold, got {:?}", outcome.held).into());
    };
    assert_eq!((held.tenant, held.code.as_str()), (T1, "ZN-M090"));
    assert!(
        held.message.contains("atlas:currency record(s) chf"),
        "{}",
        held.message
    );
    let moved: Vec<TenantId> = outcome.tenants.iter().map(|r| r.tenant).collect();
    assert_eq!(moved, [T2], "T2 upgraded past the held tenant");
    assert!(
        record_id(t.db(), &outcome.registry, T2, "atlas:currency", "chf")
            .await?
            .is_some()
    );
    assert_eq!(zn_install::held(t.db(), &[T1, T2]).await?, outcome.held);
    assert_eq!(outcome.holds, outcome.held);
    // Holding again replaces the hold; T2 has nothing left to do, so it is skipped, never T1.
    let again = executor
        .run(&modules, &[T1, T2], &Options::default())
        .await?;
    assert_eq!(again.held.len(), 1);
    assert_eq!(
        (again.skipped, again.holds.clone()),
        (1, again.held.clone())
    );
    assert_eq!(zn_install::held(t.db(), &[T1, T2]).await?.len(), 1);
    // The operator removes T1's own franc: the next run moves T1 and releases it.
    let tx = t.db().begin(T1).await?;
    tx.delete(&zn_sql::query::Delete {
        tenant: T1,
        from: TableRef {
            table: Ident::new(&money)?,
            alias: Ident::new("t")?,
        },
        ids: franc,
        filter: zn_sql::query::Cond::True,
    })
    .await?;
    tx.commit().await?;
    let fixed = executor
        .run(&modules, &[T1, T2], &Options::default())
        .await?;
    assert!(fixed.held.is_empty(), "{:?}", fixed.held);
    assert!(fixed.holds.is_empty(), "{:?}", fixed.holds);
    let moved: Vec<TenantId> = fixed.tenants.iter().map(|r| r.tenant).collect();
    assert_eq!((moved, fixed.skipped), (vec![T1], 1));
    assert_eq!(fixed.tenants[0].data.created, 1);
    assert_eq!(zn_install::held(t.db(), &[T1, T2]).await?, []);
    assert!(
        record_id(t.db(), &outcome.registry, T1, "atlas:currency", "chf")
            .await?
            .is_some()
    );
    Ok(())
}

#[tokio::test]
async fn principal_records_are_refused_before_anything_is_applied() -> Result {
    let (_t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let dir = path.write(&people(), None, Some(&empty_lock()))?;
    std::fs::create_dir_all(dir.join("data"))?;
    let users = json!({"format": 1, "model": "people:user", "records": [
        {"key": "admin", "values": {"login": "admin@example.com"}}]});
    std::fs::write(dir.join("data/user.json"), users.to_string())?;
    let err = run(&executor, &path.load()?)
        .await
        .err()
        .ok_or("the load went through")?;
    assert_eq!(err.code(), "ZN-M088", "{err}");
    assert!(
        err.to_string()
            .contains("people/data/user.json: people:user is the principal or its role model"),
        "{err}"
    );
    let (state, _) = executor.installed().await?;
    assert!(state.target.is_empty(), "nothing was applied");
    Ok(())
}

/// Copies module `base` to `to`, with `currency.json` replaced by `currencies`.
fn base_copy(to: &Path, currencies: &Json) -> Result<PathBuf> {
    let from = modules_dir().join("base");
    let dir = to.join("base");
    for sub in ["dist", "data"] {
        std::fs::create_dir_all(dir.join(sub))?;
        for entry in std::fs::read_dir(from.join(sub))? {
            let entry = entry?;
            std::fs::copy(entry.path(), dir.join(sub).join(entry.file_name()))?;
        }
    }
    std::fs::copy(from.join("schema.lock.json"), dir.join("schema.lock.json"))?;
    let body = json!({"format": 1, "model": "base:currency", "records": currencies});
    std::fs::write(dir.join("data/currency.json"), body.to_string())?;
    Ok(dir)
}

#[tokio::test]
async fn a_broken_logic_constraint_rolls_the_module_back() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    // `countries` reference `eur` and `usd` and more: keep them and break the code format of one.
    let text = std::fs::read_to_string(modules_dir().join("base/data/currency.json"))?;
    let shipped: Json = serde_json::from_str(&text)?;
    let mut records = shipped["records"].as_array().ok_or("records")?.clone();
    for r in &mut records {
        if r["key"] == "eur" {
            r["values"]["code"] = json!("eu1");
        }
    }
    base_copy(path.path(), &Json::Array(records))?;
    let outcome = run(&executor, &path.load()?).await?;
    let held: Vec<(TenantId, &str)> = outcome
        .held
        .iter()
        .map(|h| (h.tenant, h.code.as_str()))
        .collect();
    assert_eq!(
        held,
        [(T1, "ZN-M089"), (T2, "ZN-M089")],
        "every tenant is held"
    );
    for h in &outcome.held {
        assert!(
            h.message.contains("base:currency eur: breaks code_format"),
            "{}",
            h.message
        );
    }
    assert_eq!(outcome.tenants, []);
    assert!(!outcome.state.target.is_empty(), "the schema is in place");
    let tx = t.db().begin(T1).await?;
    let loaded = zn_install::shipped::store::read(&tx).await?;
    tx.rollback().await?;
    assert_eq!(loaded.len(), 0, "the module's records rolled back");
    Ok(())
}

#[tokio::test]
async fn a_key_reference_to_no_shipped_record_is_refused_before_anything_is_applied() -> Result {
    let (_t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    atlas_path(&path, &currencies("Euro", "Dollar", None))?;
    let dir = path.path().join("atlas");
    write(
        &dir,
        "data",
        "country",
        &json!([{"key": "jp", "values": {"name": "Japan", "currency": {"$key": "atlas.jpy"}}}]),
    )?;
    let err = run(&executor, &path.load()?)
        .await
        .err()
        .ok_or("the load went through")?;
    assert_eq!(err.code(), "ZN-M088", "{err}");
    assert!(err.to_string().contains("atlas.jpy"), "{err}");
    let (state, _) = executor.installed().await?;
    assert!(state.target.is_empty(), "nothing was applied");
    Ok(())
}

/// `demo/` records load with the flag, references resolved through the link table; without the
/// flag again the demo key stays (neither updated nor retired).
async fn demo_loads_on_request(
    db: &Db,
    executor: &zn_install::Executor,
    modules: &[Module],
) -> Result {
    let demo = Options {
        demo: true,
        ..Options::default()
    };
    let outcome = executor.run(modules, &[T1], &demo).await?;
    assert_eq!(outcome.tenants[0].data.created, 1);
    let zone = outcome.registry.model("atlas:zone").ok_or("zone")?;
    let Some(Storage::Link(link)) = zone.field("countries").map(|f| f.storage.clone()) else {
        return Err("no link table".into());
    };
    let alias = Ident::new("l")?;
    let links = db
        .select(&zn_sql::query::Select {
            tenant: T1,
            from: TableRef {
                table: link,
                alias: alias.clone(),
            },
            columns: vec![zn_sql::query::Col {
                alias,
                column: Ident::new("target")?,
            }],
            filter: zn_sql::query::Cond::True,
            order: vec![],
            limit: None,
            offset: None,
        })
        .await?;
    let be = record_id(db, &outcome.registry, T1, "atlas:country", "be").await?;
    assert_eq!(links, [vec![be.map(Value::Int)]]);
    let after = executor.run(modules, &[T1], &Options::default()).await?;
    assert_eq!(after.tenants[0].data, Loaded::default());
    Ok(())
}

/// Atlas currencies with `gbp` named `pound` and `eur` with `decimals`, when given.
fn money(pound: &str, decimals: Option<i64>) -> Json {
    let mut eur = json!({"code": "EUR", "name": "Euro"});
    if let Some(d) = decimals {
        eur["decimals"] = json!(d);
    }
    json!([{"key": "eur", "values": eur},
           {"key": "usd", "values": {"code": "USD", "name": "Dollar"}},
           {"key": "gbp", "values": {"code": "GBP", "name": pound}}])
}

#[tokio::test]
async fn a_record_the_tenant_deleted_is_not_recreated_while_its_key_is_still_shipped() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let outcome = executor
        .run(
            &atlas_path(&path, &money("Pound", None))?,
            &[T1],
            &Options::default(),
        )
        .await?;
    let money_table = table(&outcome, "atlas:currency")?;
    let gbp = currency(t.db(), &outcome, "gbp").await?;
    let tx = t.db().begin(T1).await?;
    tx.delete(&zn_sql::query::Delete {
        tenant: T1,
        from: TableRef {
            table: Ident::new(&money_table)?,
            alias: Ident::new("t")?,
        },
        ids: vec![gbp],
        filter: zn_sql::query::Cond::True,
    })
    .await?;
    tx.commit().await?;
    // The next release still ships `gbp`, with a new name.
    let modules = atlas_path(&path, &money("Pound sterling", None))?;
    let report = executor
        .run(&modules, &[T1], &Options::default())
        .await?
        .tenants[0]
        .data;
    assert_eq!(
        report,
        Loaded {
            skipped: 1,
            ..Loaded::default()
        }
    );
    assert_eq!(
        record_id(t.db(), &outcome.registry, T1, "atlas:currency", "gbp").await?,
        None
    );
    assert_eq!(rows(t.db(), T1, &money_table, &["id"]).await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_field_left_out_of_a_shipment_keeps_its_baseline_for_when_it_comes_back() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let outcome = executor
        .run(
            &atlas_path(&path, &money("Pound", Some(3)))?,
            &[T1],
            &Options::default(),
        )
        .await?;
    let money_table = table(&outcome, "atlas:currency")?;
    let eur = currency(t.db(), &outcome, "eur").await?;
    // A release that stops shipping `decimals` changes nothing.
    let modules = atlas_path(&path, &money("Pound", None))?;
    let report = executor.run(&modules, &[T1], &Options::default()).await?;
    assert_eq!(report.tenants[0].data, Loaded::default());
    // It comes back with a new value: the record still holds the last shipped 3, so it follows.
    let modules = atlas_path(&path, &money("Pound", Some(4)))?;
    let report = executor.run(&modules, &[T1], &Options::default()).await?;
    assert_eq!(
        report.tenants[0].data,
        Loaded {
            updated: 1,
            ..Loaded::default()
        }
    );
    let found = rows(t.db(), T1, &money_table, &["id", "decimals"]).await?;
    assert!(
        found.contains(&vec![Some(int(eur)), Some(int(4))]),
        "{found:?}"
    );
    Ok(())
}

/// Rewrites atlas's demo zone `north` to link `countries` (country keys); returns the modules.
fn north(path: &common::ModulePath, countries: &[&str]) -> Result<Vec<Module>> {
    let refs: Vec<Json> = countries
        .iter()
        .map(|c| json!({"$key": format!("atlas.{c}")}))
        .collect();
    write(
        &path.path().join("atlas"),
        "demo",
        "zone",
        &json!([{"key": "north", "values": {"name": "North", "countries": refs}}]),
    )?;
    path.load()
}

/// The link table of `atlas:zone.countries`.
fn zone_links(outcome: &zn_install::Outcome) -> Result<Ident> {
    let zone = outcome.registry.model("atlas:zone").ok_or("zone")?;
    match zone.field("countries").map(|f| f.storage.clone()) {
        Some(Storage::Link(link)) => Ok(link),
        _ => Err("no link table".into()),
    }
}

/// The country ids zone `north` links to, sorted.
async fn north_links(db: &Db, outcome: &zn_install::Outcome) -> Result<Vec<i64>> {
    let alias = Ident::new("l")?;
    let found = db
        .select(&zn_sql::query::Select {
            tenant: T1,
            from: TableRef {
                table: zone_links(outcome)?,
                alias: alias.clone(),
            },
            columns: vec![zn_sql::query::Col {
                alias,
                column: Ident::new(zn_engine::physical::LINK_TARGET)?,
            }],
            filter: zn_sql::query::Cond::True,
            order: vec![],
            limit: None,
            offset: None,
        })
        .await?;
    let mut ids: Vec<i64> = found
        .into_iter()
        .filter_map(|r| match r.first() {
            Some(Some(Value::Int(id))) => Some(*id),
            _ => None,
        })
        .collect();
    ids.sort_unstable();
    Ok(ids)
}

#[tokio::test]
async fn shipped_links_follow_a_release_unless_the_tenant_changed_them() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let demo = Options {
        demo: true,
        ..Options::default()
    };
    atlas_path(&path, &currencies("Euro", "Dollar", None))?;
    let outcome = executor.run(&north(&path, &["be"])?, &[T1], &demo).await?;
    let be = record_id(t.db(), &outcome.registry, T1, "atlas:country", "be")
        .await?
        .ok_or("no be")?;
    let us = record_id(t.db(), &outcome.registry, T1, "atlas:country", "us")
        .await?
        .ok_or("no us")?;
    // Untouched links follow the release.
    let report = executor
        .run(&north(&path, &["be", "us"])?, &[T1], &demo)
        .await?;
    let updated = Loaded {
        updated: 1,
        ..Loaded::default()
    };
    assert_eq!(report.tenants[0].data, updated);
    assert_eq!(north_links(t.db(), &outcome).await?, [be, us]);
    // The tenant unlinks `us`: the next release's links do not overwrite that.
    let zone = record_id(t.db(), &outcome.registry, T1, "atlas:zone", "north")
        .await?
        .ok_or("no north")?;
    let link = zone_links(&outcome)?;
    let tx = t.db().begin(T1).await?;
    tx.delete_links(&zn_sql::query::DeleteLinks {
        tenant: T1,
        table: link,
        source: Ident::new(zn_engine::physical::LINK_SOURCE)?,
        target: Ident::new(zn_engine::physical::LINK_TARGET)?,
        source_id: zone,
        target_ids: vec![us],
    })
    .await?;
    tx.commit().await?;
    let report = executor.run(&north(&path, &["us"])?, &[T1], &demo).await?;
    assert_eq!(
        report.tenants[0].data,
        Loaded {
            kept: 1,
            ..Loaded::default()
        }
    );
    assert_eq!(north_links(t.db(), &outcome).await?, [be]);
    Ok(())
}

#[tokio::test]
async fn a_data_load_whose_row_is_locked_is_tried_again_until_the_lock_is_free() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let outcome = executor
        .run(
            &atlas_path(&path, &currencies("Euro", "Dollar", None))?,
            &[T1],
            &Options::default(),
        )
        .await?;
    let money = table(&outcome, "atlas:currency")?;
    let eur = currency(t.db(), &outcome, "eur").await?;
    // This pool waits at most 300 ms for a lock (its writers' bound; a role setting would not
    // apply, the lane's startup options come first).
    let role = common::app_role()?;
    let mut impatient_pool = zn_sql::DbConfig::install(t.app_url());
    impatient_pool.write.lock = std::time::Duration::from_millis(300);
    let quick = Db::connect(&impatient_pool).await?;
    let impatient = zn_install::Executor::new(t.owner_url(), role, quick);
    // A tenant transaction holds the euro's row (rewriting its name unchanged).
    let holder = t.db().begin(T1).await?;
    holder
        .update(&Update {
            tenant: T1,
            from: TableRef {
                table: Ident::new(&money)?,
                alias: Ident::new("t")?,
            },
            columns: vec![Ident::new("name")?],
            computed: Vec::new(),
            rows: vec![(eur, vec![Some(txt("Euro"))])],
            filter: zn_sql::query::Cond::True,
            old: Vec::new(),
            money: Vec::new(),
        })
        .await?;
    let modules = atlas_path(&path, &currencies("Euro (EU)", "Dollar", None))?;
    let once = Options {
        retry: zn_install::Retry {
            attempts: 1,
            ..zn_install::Retry::DEFAULT
        },
        ..Options::default()
    };
    match impatient.run(&modules, &[T1], &once).await {
        Err(zn_install::InstallError::Db { step, error }) => {
            assert_eq!(error.sqlstate(), Some("55P03"), "{step}: {error}");
            assert!(step.contains("shipped atlas:currency"), "{step}");
        }
        other => return Err(format!("expected a lock timeout, got {other:?}").into()),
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
        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
        holder.commit().await
    };
    let (ran, released) = tokio::join!(impatient.run(&modules, &[T1], &patient), release);
    released?;
    assert_eq!(
        ran?.tenants[0].data,
        Loaded {
            updated: 1,
            ..Loaded::default()
        }
    );
    let names = rows(t.db(), T1, &money, &["id", "name"]).await?;
    assert!(
        names.contains(&vec![Some(int(eur)), Some(txt("Euro (EU)"))]),
        "{names:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_held_tenant_holds_back_the_contract_of_its_release() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let both = [T1, T2];
    let v1 = atlas_path(&path, &currencies("Euro", "Dollar", None))?;
    let outcome = executor.run(&v1, &both, &Options::default()).await?;
    let money = table(&outcome, "atlas:currency")?;
    // The data-only release v2 records no schema release: v1's stays expanded, its contract pending.
    let pending = outcome.release.ok_or("v1 recorded no release")?;
    let franc = common::insert(
        t.db(),
        T1,
        &money,
        &["code", "name", "decimals"],
        vec![vec![Some(txt("CHF")), Some(txt("Franc")), Some(int(2))]],
    )
    .await?;
    let v2 = atlas_path(&path, &currencies("Euro", "Dollar", Some(("chf", "CHF"))))?;
    let held = executor.run(&v2, &both, &Options::default()).await?;
    assert_eq!(held.held.len(), 1);
    // Asked for, the contract waits while T1 is held.
    let contract = Options {
        contract: true,
        ..Options::default()
    };
    assert_eq!(executor.run(&v2, &both, &contract).await?.contracted, None);
    // A new release would contract v1 first: refused while T1 is held.
    let mut bumped = atlas();
    bumped["module"]["version"] = json!("1.1.0");
    path.write(&bumped, None, Some(&empty_lock()))?;
    let v3 = path.load()?;
    let err = executor
        .run(&v3, &both, &Options::default())
        .await
        .err()
        .ok_or("the new release went through")?;
    assert_eq!(err.code(), "ZN-M091", "{err}");
    assert!(
        err.to_string().contains(&format!(
            "release {pending} cannot be contracted while tenant(s) 1"
        )),
        "{err}"
    );
    // Fixed and run again, T1 is released; then the new release contracts v1.
    let tx = t.db().begin(T1).await?;
    tx.delete(&zn_sql::query::Delete {
        tenant: T1,
        from: TableRef {
            table: Ident::new(&money)?,
            alias: Ident::new("t")?,
        },
        ids: franc,
        filter: zn_sql::query::Cond::True,
    })
    .await?;
    tx.commit().await?;
    let fixed = executor.run(&v2, &both, &Options::default()).await?;
    assert_eq!(fixed.held, []);
    let next = executor.run(&v3, &both, &Options::default()).await?;
    assert_eq!(next.contracted, Some(pending));
    assert!(next.release.is_some());
    Ok(())
}

#[tokio::test]
async fn a_changed_data_file_moves_every_tenant_and_demo_files_only_when_they_load() -> Result {
    // Tenants already up to date are skipped (decisions 5 "Tenants already up to date"), but the
    // shipped files are part of their target: a changed one moves every tenant, and so does a
    // changed demo file in a run that loads demo data.
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let modules = atlas_path(&path, &currencies("Euro", "Dollar", None))?;
    run(&executor, &modules).await?;
    let same = run(&executor, &modules).await?;
    assert_eq!((same.tenants.len(), same.skipped), (0, 2));
    let modules = atlas_path(&path, &currencies("Euro", "US dollar", None))?;
    let changed = run(&executor, &modules).await?;
    assert_eq!(changed.skipped, 0);
    for report in &changed.tenants {
        assert_eq!(report.data.updated, 1, "{report:?}");
    }
    // Demo data: the first run that loads it moves the tenants, the next one skips them.
    let demo = Options {
        demo: true,
        ..Options::default()
    };
    let with_demo = executor.run(&modules, &[T1, T2], &demo).await?;
    assert_eq!((with_demo.tenants.len(), with_demo.skipped), (2, 0));
    assert_eq!(executor.run(&modules, &[T1, T2], &demo).await?.skipped, 2);
    // A changed demo file moves the tenants in a run that loads demo data (a run without it
    // never reads one: the key's unit tests).
    let dir = path.write(&atlas(), None, Some(&empty_lock()))?;
    write(
        &dir,
        "demo",
        "zone",
        &json!([{"key": "north", "values": {"name": "North and more",
                                            "countries": [{"$key": "atlas.be"}]}}]),
    )?;
    let modules = path.load()?;
    let plain = run(&executor, &modules).await?;
    assert_eq!(
        plain.skipped, 0,
        "a run without demo data after one with it"
    );
    assert_eq!(run(&executor, &modules).await?.skipped, 2);
    let demo_changed = executor.run(&modules, &[T1, T2], &demo).await?;
    assert_eq!((demo_changed.tenants.len(), demo_changed.skipped), (2, 0));
    let zones = table(&demo_changed, "atlas:zone")?;
    for tenant in [T1, T2] {
        assert_eq!(
            rows(t.db(), tenant, &zones, &["name"]).await?,
            [vec![Some(txt("North and more"))]]
        );
    }
    Ok(())
}

// ── Shipped data stays inside the module (review of 2026-12-18) ──

/// Plants a link into a module folder (the module folder, the outside file).
type Plant = fn(&Path, &Path) -> std::io::Result<()>;

/// A symbolic link in `data/` or `demo/` (to a file outside the module or to a folder), a special
/// file, or a linked `demo/` folder, is refused with `ZN-M076` naming the path, never what it points
/// to; the outside file is never read.
#[test]
fn shipped_data_never_follows_a_link_out_of_the_module() -> Result {
    let outside = std::env::temp_dir().join(format!("zn-install-outside-{}", std::process::id()));
    std::fs::create_dir_all(&outside)?;
    let canary = outside.join("canary.json");
    std::fs::write(&canary, r#"{"canary-outside-text": true}"#)?;
    let cases: [(&str, Plant); 4] = [
        ("data/country.json", |dir, canary| {
            std::fs::remove_file(dir.join("data/country.json"))?;
            std::os::unix::fs::symlink(canary, dir.join("data/country.json"))
        }),
        ("demo/zone.json", |dir, _| {
            std::fs::remove_file(dir.join("demo/zone.json"))?;
            std::os::unix::net::UnixListener::bind(dir.join("demo/zone.json")).map(drop)
        }),
        ("data/more", |dir, canary| {
            std::os::unix::fs::symlink(canary.parent().unwrap_or(canary), dir.join("data/more"))
        }),
        ("demo", |dir, canary| {
            std::fs::remove_dir_all(dir.join("demo"))?;
            std::os::unix::fs::symlink(canary.parent().unwrap_or(canary), dir.join("demo"))
        }),
    ];
    for (at, plant) in cases {
        let path = common::ModulePath::new()?;
        let modules = atlas_path(&path, &currencies("Euro", "Dollar", None))?;
        let atlas = modules
            .iter()
            .find(|m| m.name() == "atlas")
            .ok_or("no atlas")?;
        // The module reads cleanly before the link is planted.
        assert!(
            zn_install::shipped::read(atlas).is_ok(),
            "{at}: clean module refused"
        );
        plant(&atlas.dir, &canary)?;
        let Err(e) = zn_install::shipped::read(atlas) else {
            panic!("{at}: a link was followed");
        };
        let text = format!("{e} {e:?}");
        assert_eq!(e.code(), "ZN-M076", "{at}: {text}");
        assert!(text.contains(at), "{at}: the path is named: {text}");
        assert!(
            !text.contains("canary-outside-text"),
            "{at}: the target's text leaked: {text}"
        );
    }
    std::fs::remove_dir_all(&outside)?;
    Ok(())
}

// ── Shipped data numbers its records | docs/decisions.md 7.17 parts 4 and 5 ──

/// Module `ledger`: an entry numbered gaplessly on create, `E{year}-{n:3}` per year of `booked_on`.
fn ledger() -> Json {
    json!({"format": 1,
        "module": {"name": "ledger", "version": "1.0.0", "framework": "^0.1", "label": "Ledger",
                   "summary": "Numbered entries"},
        "models": [
            {"id": "ledger:entry", "stable_id": 1, "label": "Entry", "help": "An entry",
             "fields": [
                {"name": "name", "stable_id": 1, "label": "Name", "help": "Its name",
                 "type": {"kind": "string", "max": 40}, "required": true, "pii": false},
                {"name": "number", "stable_id": 2, "label": "Number", "help": "Its number",
                 "type": {"kind": "string", "max": 40}, "readonly": true, "pii": false,
                 "sequence": {"kind": "gapless", "format": "E{year}-{n:3}", "reset": "year",
                              "scope": [], "date": "booked_on", "assign": "create", "start": 1}},
                {"name": "booked_on", "stable_id": 3, "label": "Booked on", "help": "Its day",
                 "type": {"kind": "date"}, "pii": false}]}]})
}

/// Writes ledger with `entries` and loads it.
fn ledger_path(path: &common::ModulePath, entries: &Json) -> Result<Vec<Module>> {
    let dir = path.write(&ledger(), None, Some(&empty_lock()))?;
    std::fs::create_dir_all(dir.join("data"))?;
    let body = json!({"format": 1, "model": "ledger:entry", "records": entries});
    std::fs::write(dir.join("data/entry.json"), body.to_string())?;
    path.load()
}

#[tokio::test]
async fn shipped_records_draw_before_the_commit_and_a_release_never_moves_a_number() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    // A shipped number is kept and raises its series past it; the other entry draws after it.
    let modules = ledger_path(
        &path,
        &json!([
            {"key": "a", "values": {"name": "A", "booked_on": "2026-03-01"}},
            {"key": "b", "values": {"name": "B", "booked_on": "2026-05-01", "number": "E2026-010"}},
        ]),
    )?;
    let outcome = executor.run(&modules, &[T1], &Options::default()).await?;
    assert_eq!(outcome.tenants[0].data.created, 2);
    let entries = table(&outcome, "ledger:entry")?;
    let date = |d: &str| Value::Date(d.to_owned());
    let read = || rows(t.db(), T1, &entries, &["name", "number", "booked_on"]);
    assert_eq!(
        read().await?,
        [
            vec![
                Some(txt("A")),
                Some(txt("E2026-011")),
                Some(date("2026-03-01"))
            ],
            vec![
                Some(txt("B")),
                Some(txt("E2026-010")),
                Some(date("2026-05-01"))
            ],
        ]
    );
    // The next release changes a's number and moves b into another year: both kept (a number
    // never changes, a numbered record never leaves its series); a's name follows; c draws on.
    let modules = ledger_path(
        &path,
        &json!([
            {"key": "a", "values": {"name": "A2", "booked_on": "2026-03-01", "number": "E2026-099"}},
            {"key": "b", "values": {"name": "B", "booked_on": "2027-01-01", "number": "E2026-010"}},
            {"key": "c", "values": {"name": "C", "booked_on": "2026-07-01"}},
        ]),
    )?;
    let report = executor
        .run(&modules, &[T1], &Options::default())
        .await?
        .tenants[0]
        .data;
    assert_eq!(
        report,
        Loaded {
            created: 1,
            updated: 1,
            kept: 2,
            skipped: 0,
            retired: 0,
            waiting: 0,
            halvings: 0
        }
    );
    assert_eq!(
        read().await?,
        [
            vec![
                Some(txt("A2")),
                Some(txt("E2026-011")),
                Some(date("2026-03-01"))
            ],
            vec![
                Some(txt("B")),
                Some(txt("E2026-010")),
                Some(date("2026-05-01"))
            ],
            vec![
                Some(txt("C")),
                Some(txt("E2026-012")),
                Some(date("2026-07-01"))
            ],
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_record_being_deleted_reads_as_gone_to_a_shipped_load() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let outcome = executor
        .run(
            &atlas_path(&path, &money("Pound", None))?,
            &[T1],
            &Options::default(),
        )
        .await?;
    let money_table = table(&outcome, "atlas:currency")?;
    let gbp = currency(t.db(), &outcome, "gbp").await?;
    // A delete job holds `gbp` (as the job will: a job row and a work row).
    hold_in_job(&t, &money_table, gbp).await?;
    // The next release renames it: the load skips it as gone, writes nothing to it and leaves the
    // change waiting.
    let modules = atlas_path(&path, &money("Pound sterling", None))?;
    let report = executor
        .run(&modules, &[T1], &Options::default())
        .await?
        .tenants[0]
        .data;
    assert_eq!(
        report,
        Loaded {
            skipped: 1,
            waiting: 1,
            ..Loaded::default()
        }
    );
    let found = rows(t.db(), T1, &money_table, &["id", "name"]).await?;
    assert!(
        found.contains(&vec![Some(int(gbp)), Some(txt("Pound"))]),
        "{found:?}"
    );
    // A new shipped record pointing at it: created, its reference left empty and its shipment of
    // that reference unrecorded, so a later run sets it if the job lets the record go.
    let dir = path.path().join("atlas");
    write(
        &dir,
        "data",
        "country",
        &json!([{"key": "be", "values": {"name": "Belgium", "currency": {"$key": "atlas.eur"}}},
                {"key": "us", "values": {"name": "United States", "currency": {"$key": "atlas.usd"}}},
                {"key": "uk", "values": {"name": "United Kingdom", "currency": {"$key": "atlas.gbp"}}}]),
    )?;
    let report = executor
        .run(&path.load()?, &[T1], &Options::default())
        .await?
        .tenants[0]
        .data;
    // `gbp`'s change is skipped again: it was never recorded as shipped while the job held it.
    assert_eq!(
        report,
        Loaded {
            created: 1,
            skipped: 1,
            waiting: 2,
            ..Loaded::default()
        }
    );
    let countries = table(&outcome, "atlas:country")?;
    let found = rows(t.db(), T1, &countries, &["name", "currency"]).await?;
    assert!(
        found.contains(&vec![Some(txt("United Kingdom")), None]),
        "{found:?}"
    );
    // The job lets it go (refused): the next release applies its change, as the skipped one was
    // never recorded as shipped, and sets the reference "uk" waited with.
    zn_sql::admin::Admin::connect(t.owner_url())
        .await?
        .script(&format!(
            "SELECT set_config('zn.tenant_id', '{tenant}', false);
             DELETE FROM zn_cascade WHERE tenant_id = {tenant};",
            tenant = T1.0
        ))
        .await?;
    write(&dir, "data", "currency", &money("Sterling", None))?;
    let report = executor
        .run(&path.load()?, &[T1], &Options::default())
        .await?;
    assert_eq!(
        report.tenants.first().map(|t| &t.data),
        Some(&Loaded {
            updated: 2,
            ..Loaded::default()
        })
    );
    let found = rows(t.db(), T1, &money_table, &["id", "name"]).await?;
    assert!(
        found.contains(&vec![Some(int(gbp)), Some(txt("Sterling"))]),
        "{found:?}"
    );
    let found = rows(t.db(), T1, &countries, &["name", "currency"]).await?;
    assert!(
        found.contains(&vec![Some(txt("United Kingdom")), Some(int(gbp))]),
        "{found:?}"
    );
    Ok(())
}

// ── A shipped reference to a record being deleted | docs/decisions.md 2.2 ──

/// Puts record `id` of `table` into a live delete job of T1; returns the job's id.
async fn hold_in_job(t: &zn_testkit::TestDb, table: &str, id: i64) -> Result<i64> {
    let admin = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    admin
        .script(&format!(
            "SELECT set_config('zn.tenant_id', '{tenant}', false);
             WITH job AS (INSERT INTO zn_cascade (tenant_id, model, state, edges)
                          VALUES ({tenant}, '{table}', 'fencing', '\\x{zero}'::bytea)
                          RETURNING id)
             INSERT INTO zn_cascade_work (tenant_id, model, id, job)
               SELECT {tenant}, '{table}', {id}, id FROM job;",
            tenant = T1.0,
            zero = "00".repeat(32),
        ))
        .await?;
    let found = rows(t.db(), T1, "zn_cascade", &["id"]).await?;
    match found.last().and_then(|r| r.first()) {
        Some(Some(Value::Int(job))) => Ok(*job),
        other => Err(format!("no job: {other:?}").into()),
    }
}

/// The recorded shipment of country `key`'s field `stable` (its stable id), if any.
async fn shipped_field(t: &zn_testkit::TestDb, key: &str, stable: &str) -> Result<Option<Json>> {
    let tx = t.db().begin(T1).await?;
    let loaded = zn_install::shipped::store::read(&tx).await?;
    tx.rollback().await?;
    Ok(loaded
        .into_iter()
        .find(|r| r.module == "atlas" && r.key == key)
        .and_then(|r| r.shipped.get(stable).cloned()))
}

#[tokio::test]
async fn shipped_ref_to_record_being_deleted_stays_unrecorded() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let outcome = executor
        .run(
            &atlas_path(&path, &money("Pound", None))?,
            &[T1],
            &Options::default(),
        )
        .await?;
    let money_table = table(&outcome, "atlas:currency")?;
    let countries = table(&outcome, "atlas:country")?;
    let (gbp, usd) = (
        currency(t.db(), &outcome, "gbp").await?,
        currency(t.db(), &outcome, "usd").await?,
    );
    // Delete jobs hold `gbp` (refused later) and `usd` (deleted later).
    let gbp_job = hold_in_job(&t, &money_table, gbp).await?;
    let usd_job = hold_in_job(&t, &money_table, usd).await?;
    // A new country names `gbp`; Belgium's currency moves to `usd`.
    let dir = path.path().join("atlas");
    let shipped_countries = json!([
        {"key": "be", "values": {"name": "Belgium", "currency": {"$key": "atlas.usd"}}},
        {"key": "us", "values": {"name": "United States", "currency": {"$key": "atlas.usd"}}},
        {"key": "uk", "values": {"name": "United Kingdom", "currency": {"$key": "atlas.gbp"}}}]);
    write(&dir, "data", "country", &shipped_countries)?;
    let modules = path.load()?;
    let report = executor.run(&modules, &[T1], &Options::default()).await?;
    // "uk" is created with no currency and Belgium keeps `eur`; neither reference is recorded as
    // shipped, and the tenant is not recorded as up to date.
    assert_eq!(
        report.tenants[0].data,
        Loaded {
            created: 1,
            waiting: 2,
            ..Loaded::default()
        }
    );
    let eur = currency(t.db(), &outcome, "eur").await?;
    let found = rows(t.db(), T1, &countries, &["name", "currency"]).await?;
    assert!(
        found.contains(&vec![Some(txt("United Kingdom")), None]),
        "{found:?}"
    );
    assert!(
        found.contains(&vec![Some(txt("Belgium")), Some(int(eur))]),
        "{found:?}"
    );
    assert_eq!(shipped_field(&t, "uk", "2").await?, None);
    assert_eq!(
        shipped_field(&t, "be", "2").await?,
        Some(json!({"$key": "atlas.eur"}))
    );
    // While the jobs live, the next run (nothing changed) moves the tenant again and waits again.
    let again = executor.run(&modules, &[T1], &Options::default()).await?;
    assert_eq!((again.skipped, again.tenants.len()), (0, 1));
    assert_eq!(again.tenants[0].data.waiting, 2);
    // `gbp`'s job is refused (its rows go) and `usd`'s ends done (the record is gone).
    zn_sql::admin::Admin::connect(t.owner_url())
        .await?
        .script(&format!(
            "SELECT set_config('zn.tenant_id', '{tenant}', false);
             DELETE FROM zn_cascade WHERE tenant_id = {tenant} AND id IN ({gbp_job}, {usd_job});
             UPDATE {countries} SET currency = NULL WHERE tenant_id = {tenant} AND currency = {usd};
             DELETE FROM {money_table} WHERE tenant_id = {tenant} AND id = {usd};",
            tenant = T1.0
        ))
        .await?;
    // The next run sets "uk" to `gbp` and records it; Belgium's reference names a record now gone,
    // so the rule for an optional reference to a deleted record applies: it is emptied, and the
    // shipment is recorded.
    let report = executor.run(&modules, &[T1], &Options::default()).await?;
    assert_eq!(
        report.tenants[0].data,
        Loaded {
            updated: 2,
            ..Loaded::default()
        }
    );
    let found = rows(t.db(), T1, &countries, &["name", "currency"]).await?;
    assert!(
        found.contains(&vec![Some(txt("United Kingdom")), Some(int(gbp))]),
        "{found:?}"
    );
    assert!(
        found.contains(&vec![Some(txt("Belgium")), None]),
        "{found:?}"
    );
    assert_eq!(
        shipped_field(&t, "uk", "2").await?,
        Some(json!({"$key": "atlas.gbp"}))
    );
    assert_eq!(
        shipped_field(&t, "be", "2").await?,
        Some(json!({"$key": "atlas.usd"}))
    );
    // Now the tenant is up to date: a run with nothing changed skips it.
    let last = executor.run(&modules, &[T1], &Options::default()).await?;
    assert_eq!((last.skipped, last.tenants.len()), (1, 0));
    Ok(())
}

// ── Settle pages | docs/decisions.md 2.2 "Settle pages" ──

/// Writes `people` and `shop` (V1) with `orders` shipped orders, each with one shipped line of
/// amount `n` (its number), and loads them; no data files when `orders` is 0.
fn shop_shipping(path: &common::ModulePath, orders: u32) -> Result<Vec<Module>> {
    path.write(&people(), None, Some(&empty_lock()))?;
    let dir = path.write(
        &common::shop(common::Shop::V1),
        Some(common::LOGIC),
        Some(&common::shop_lock(common::Shop::V1)),
    )?;
    if orders == 0 {
        return path.load();
    }
    std::fs::create_dir_all(dir.join("data"))?;
    let order: Vec<Json> = (1..=orders)
        .map(|n| json!({"key": format!("o{n}"), "values": {"number": format!("O{n}")}}))
        .collect();
    let line: Vec<Json> = (1..=orders)
        .map(|n| {
            json!({"key": format!("l{n}"),
                   "values": {"order": {"$key": format!("shop.o{n}")}, "amount": format!("{n}")}})
        })
        .collect();
    for (entity, records) in [("order", order), ("line", line)] {
        let body = json!({"format": 1, "model": format!("shop:{entity}"), "records": records});
        std::fs::write(dir.join(format!("data/{entity}.json")), body.to_string())?;
    }
    path.load()
}

#[tokio::test]
async fn shipped_load_settle_pages() -> Result {
    // 25 shipped lines make 25 orders' totals due: three settle pages of 10 (the install's
    // `ZN_INSTALL_PAGE_ROWS`), two more than one page of 1,000. Each further page sends the read
    // of what exists, the load (two statements: the orders, their lines), the read of the
    // current values and the `UPDATE`. The modules are installed first without data, so the
    // measured run loads the data alone: a fresh install's recompute of `total` pages too.
    let paged = |rows: u64| -> Result<Options> {
        Ok(Options {
            page_rows: zn_install::PageRows::new(rows)?,
            ..Options::default()
        })
    };
    let path = common::ModulePath::new()?;
    let bare = shop_shipping(&path, 0)?;
    let (t, executor) = database().await?;
    let (_t2, other) = database().await?;
    for (install, rows) in [(&executor, 10), (&other, 1_000)] {
        let first = install.run(&bare, &[T1], &paged(rows)?).await?;
        assert_eq!(first.tenants[0].data, Loaded::default());
    }
    let modules = shop_shipping(&path, 25)?;
    let (outcome, in_pages) =
        zn_testkit::measure(Box::pin(executor.run(&modules, &[T1], &paged(10)?))).await;
    let outcome = outcome?;
    assert_eq!(outcome.tenants[0].data.created, 50);
    assert_eq!(outcome.tenants[0].recomputed, 0, "{:?}", outcome.tenants);
    let (one, one_page) =
        zn_testkit::measure(Box::pin(other.run(&modules, &[T1], &paged(1_000)?))).await;
    assert_eq!(one?.tenants[0].data.created, 50);
    assert_eq!(
        in_pages.statements,
        one_page.statements + 2 * 5,
        "three settle pages of the 25 orders"
    );
    let mut totals: Vec<Option<Value>> = rows(t.db(), T1, "shop_order", &["total"])
        .await?
        .into_iter()
        .map(|mut r| r.remove(0))
        .collect();
    totals.sort_by_key(|v| format!("{v:?}"));
    let mut expected: Vec<Option<Value>> = (1..=25)
        .map(|n| Some(common::dec(&format!("{n}.00"))))
        .collect();
    expected.sort_by_key(|v| format!("{v:?}"));
    assert_eq!(totals, expected, "every total recomputed");
    // A second run changes nothing: the tenant is up to date.
    let again = executor.run(&modules, &[T1], &paged(10)?).await?;
    assert_eq!(
        (again.tenants.len(), again.skipped),
        (0, 1),
        "{:?}",
        again.tenants
    );
    Ok(())
}

// ── What reads the date a numbering fills | docs/decisions.md 7.17 part 2, #1010 ──

const DUE: &str = r#"export function dueOn(batch) {
  const day = batch.cols["booked_on"], has = batch.valid["booked_on"], n = batch.length;
  const due_on = new Int32Array(n), valid = new Uint8Array(Math.ceil(n / 8));
  for (let i = 0; i < n; i += 1) {
    if (has !== undefined && ((has[i >> 3] >> (i & 7)) & 1) === 0) continue;
    due_on[i] = day[i] + 30;
    valid[i >> 3] |= 1 << (i & 7);
  }
  return { cols: { due_on }, valid: { due_on: valid } };
}
export function bookedLate(batch) {
  const day = batch.cols["booked_on"], has = batch.valid["booked_on"], early = [];
  for (let row = 0; row < batch.length; row += 1) {
    if (has !== undefined && ((has[row >> 3] >> (row & 7)) & 1) === 0) continue;
    if (day[row] < 18262) early.push({ row, field: "booked_on", message: "Booked before 2020" });
  }
  return early;
}
export function bookedKnown(batch) {
  const has = batch.valid["booked_on"], open = [];
  for (let row = 0; row < batch.length; row += 1) {
    if (has === undefined || ((has[row >> 3] >> (row & 7)) & 1) === 1) continue;
    open.push({ row, field: "booked_on", message: "Booked on no day" });
  }
  return open;
}
"#;

/// [`ledger`] numbered once an entry is posted, with `due_on`, a stored date 30 days after
/// `booked_on`, and the constraint `booked_late` (booked from 2020 on, or not yet); shipping
/// `entries`.
fn due_ledger_path(path: &common::ModulePath, entries: &Json) -> Result<Vec<Module>> {
    checked_ledger_path(path, entries, "bookedLate")
}

/// [`due_ledger_path`] with the function `check` as its constraint on `booked_on`.
fn checked_ledger_path(
    path: &common::ModulePath,
    entries: &Json,
    check: &str,
) -> Result<Vec<Module>> {
    let mut module = ledger();
    let fields = module["models"][0]["fields"]
        .as_array_mut()
        .ok_or("no fields")?;
    fields[1]["sequence"]["assign"] = json!({"when": {"state": ["posted"]}});
    fields.push(
        json!({"name": "state", "stable_id": 4, "label": "State", "help": "Where it is",
                       "type": {"kind": "enum", "values": [
                           {"key": "open", "label": "Open"}, {"key": "posted", "label": "Posted"}]},
                       "required": true}),
    );
    fields.push(
        json!({"name": "due_on", "stable_id": 5, "label": "Due on", "help": "30 days later",
                       "type": {"kind": "date"}, "readonly": true, "pii": false,
                       "compute": {"function": "dueOn", "depends": ["booked_on"], "store": true}}),
    );
    module["models"][0]["constraints"] = json!([
        {"kind": "logic", "name": "booked_late", "function": check,
         "depends": ["booked_on"], "message": "Booked before 2020"}]);
    module["logic"] = json!({"file": "dist/logic.js",
                             "sha256": zn_install::bundle::sha256_hex(DUE.as_bytes()),
                             "exports": [check, "dueOn"],
                             "files": [{"path": "logic/entry.ts", "line": 1}]});
    let dir = path.write(&module, Some(DUE), Some(&empty_lock()))?;
    std::fs::create_dir_all(dir.join("data"))?;
    let body = json!({"format": 1, "model": "ledger:entry", "records": entries});
    std::fs::write(dir.join("data/entry.json"), body.to_string())?;
    path.load()
}

#[tokio::test]
async fn a_shipped_record_whose_date_is_filled_computes_from_it() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let entry =
        |key: &str, state: &str| json!({"key": key, "values": {"name": key, "state": state}});
    // `a` is created posted, without a date; `b` still open.
    let modules = due_ledger_path(&path, &json!([entry("a", "posted"), entry("b", "open")]))?;
    let outcome = executor.run(&modules, &[T1], &Options::default()).await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    let entries = table(&outcome, "ledger:entry")?;
    let read = || async {
        let found = rows(t.db(), T1, &entries, &["number", "booked_on", "due_on"]).await?;
        Ok::<_, Box<dyn std::error::Error>>(found)
    };
    let due = |row: &[Option<Value>]| match row {
        [
            Some(Value::Text(_)),
            Some(Value::Date(booked)),
            Some(Value::Date(due)),
        ] => {
            let day = |d: &str| zn_logic::calendar::parse_date(d);
            day(booked).is_some() && day(due) == day(booked).map(|d| d + 30)
        }
        _ => false,
    };
    let found = read().await?;
    assert!(due(&found[0]), "created: {found:?}");
    assert_eq!(found[1], [None, None, None]);
    // The next release posts `b`: its date is filled by the update, and its due date follows.
    let modules = due_ledger_path(&path, &json!([entry("a", "posted"), entry("b", "posted")]))?;
    let outcome = executor.run(&modules, &[T1], &Options::default()).await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    let found = read().await?;
    assert!(due(&found[0]) && due(&found[1]), "updated: {found:?}");
    // The filled date is the tenant's, never recorded as shipped (stable id 3).
    let tx = t.db().begin(T1).await?;
    let loaded = zn_install::shipped::store::read(&tx).await?;
    tx.rollback().await?;
    let shipped: Vec<_> = loaded.iter().filter(|r| r.module == "ledger").collect();
    assert_eq!(shipped.len(), 2);
    for r in shipped {
        assert_eq!(
            r.shipped.keys().collect::<Vec<_>>(),
            ["1", "4"],
            "{}",
            r.key
        );
    }
    Ok(())
}

/// A release that posts an entry the tenant dated fills nothing, so a constraint on the date does not
/// judge the tenant's: the entry is numbered in that date's year and the tenant is not held.
#[tokio::test]
async fn a_release_judges_no_date_the_tenant_gave() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let entry = |state: &str| json!([{"key": "a", "values": {"name": "a", "state": state}}]);
    let modules = due_ledger_path(&path, &entry("open"))?;
    let outcome = executor.run(&modules, &[T1], &Options::default()).await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    let entries = table(&outcome, "ledger:entry")?;
    let id = record_id(t.db(), &outcome.registry, T1, "ledger:entry", "a")
        .await?
        .ok_or("no a")?;
    let day = Some(Value::Date("2019-03-01".to_owned()));
    tenant_writes(t.db(), &entries, id, &[("booked_on", day.clone())]).await?;
    let modules = due_ledger_path(&path, &entry("posted"))?;
    let outcome = executor.run(&modules, &[T1], &Options::default()).await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    assert_eq!(
        rows(t.db(), T1, &entries, &["number", "booked_on"]).await?,
        [vec![Some(txt("E2019-001")), day]]
    );
    Ok(())
}

/// Writes `values` to the columns of entry `id`, as the tenant's own change.
async fn tenant_writes(
    db: &Db,
    entries: &str,
    id: i64,
    values: &[(&str, Option<Value>)],
) -> Result {
    let columns = values.iter().map(|(c, _)| Ident::new(c));
    let columns = columns.collect::<std::result::Result<Vec<_>, _>>()?;
    let tx = db.begin(T1).await?;
    tx.update(&Update {
        tenant: T1,
        from: TableRef {
            table: Ident::new(entries)?,
            alias: Ident::new("t")?,
        },
        columns,
        computed: Vec::new(),
        rows: vec![(id, values.iter().map(|(_, v)| v.clone()).collect())],
        filter: zn_sql::query::Cond::True,
        old: Vec::new(),
        money: Vec::new(),
    })
    .await?;
    tx.commit().await?;
    Ok(())
}

/// A release that posts an entry holding a number outside the format and no date numbers nothing and
/// fills nothing, so a constraint that refuses an empty date does not judge it and the tenant is not
/// held.
#[tokio::test]
async fn a_release_judges_no_empty_date_beside_a_number() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let release = |state: &str| {
        let values = json!({"name": "a", "state": state, "booked_on": "2026-03-01"});
        checked_ledger_path(
            &path,
            &json!([{"key": "a", "values": values}]),
            "bookedKnown",
        )
    };
    let outcome = executor
        .run(&release("open")?, &[T1], &Options::default())
        .await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    let entries = table(&outcome, "ledger:entry")?;
    let id = record_id(t.db(), &outcome.registry, T1, "ledger:entry", "a")
        .await?
        .ok_or("no a")?;
    let number = Some(txt("LEGACY-7"));
    let left = [("number", number.clone()), ("booked_on", None)];
    tenant_writes(t.db(), &entries, id, &left).await?;
    let outcome = executor
        .run(&release("posted")?, &[T1], &Options::default())
        .await?;
    assert!(outcome.held.is_empty(), "{:?}", outcome.held);
    assert_eq!(
        rows(t.db(), T1, &entries, &["state", "number", "booked_on"]).await?,
        [vec![Some(txt("posted")), number, None]]
    );
    Ok(())
}

// ── A shipped change beside a request | docs/decisions.md 2.2 "Values read through references", #998 ──

const TARIFF: &str = r#"export function copyAmount(batch) { return { cols: { paid: batch.cols["rate"].cols["amount"] } }; }
"#;

/// Module `tariff`: a rate, shipped with `amount`, and uses that store the amount of the rate they name.
fn tariff_path(path: &common::ModulePath, amount: &str) -> Result<Vec<Module>> {
    let name = json!({"name": "name", "stable_id": 1, "label": "Name", "help": "Its name",
                      "type": {"kind": "string", "max": 40}, "required": true, "pii": false});
    let figure = |name: &str, id: u32| {
        json!({"name": name, "stable_id": id, "label": "Amount", "help": "An amount",
               "type": {"kind": "decimal", "precision": 12, "scale": 2}})
    };
    let mut paid = figure("paid", 3);
    paid["compute"] = json!({"function": "copyAmount", "depends": ["rate.amount"], "store": true});
    let module = json!({"format": 1,
        "module": {"name": "tariff", "version": "1.0.0", "framework": "^0.1", "label": "Tariff",
                   "summary": "Rates and their uses"},
        "models": [
            {"id": "tariff:rate", "stable_id": 1, "label": "Rate", "help": "A rate",
             "fields": [name.clone(), figure("amount", 2)]},
            {"id": "tariff:use", "stable_id": 2, "label": "Use", "help": "A use of a rate",
             "fields": [name,
                {"name": "rate", "stable_id": 2, "label": "Rate", "help": "Its rate",
                 "type": {"kind": "ref", "target": "tariff:rate"}, "required": true},
                paid]}],
        "logic": {"file": "dist/logic.js", "sha256": zn_install::bundle::sha256_hex(TARIFF.as_bytes()),
                  "exports": ["copyAmount"], "files": [{"path": "logic/use.ts", "line": 1}]}});
    let dir = path.write(&module, Some(TARIFF), Some(&empty_lock()))?;
    std::fs::create_dir_all(dir.join("data"))?;
    let body = json!({"format": 1, "model": "tariff:rate", "records": [
        {"key": "base", "values": {"name": "Base", "amount": amount}}]});
    std::fs::write(dir.join("data/rate.json"), body.to_string())?;
    path.load()
}

/// A request has read the shipped rate and adds a use of it, not committed. A load that only took the rate
/// as its `UPDATE` does would pass it by, look for the uses, miss it and leave it at the old amount for good.
#[tokio::test]
async fn a_shipped_value_waits_for_an_open_record_that_reads_it() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let outcome = run(&executor, &tariff_path(&path, "1.00")?).await?;
    let base = record_id(t.db(), &outcome.registry, T1, "tariff:rate", "base")
        .await?
        .ok_or("no rate")?;
    let (uses, columns) = (table(&outcome, "tariff:use")?, ["name", "rate", "paid"]);
    let a_use = |name: &str| vec![Some(txt(name)), Some(int(base)), Some(common::dec("1.00"))];
    common::insert(t.db(), T1, &uses, &columns, vec![a_use("First")]).await?;
    let open = t.db().begin(T1).await?;
    open.insert(&zn_sql::query::Insert {
        tenant: T1,
        table: Ident::new(&uses)?,
        alias: Ident::new(&uses)?,
        columns: columns
            .iter()
            .map(|c| Ident::new(c))
            .collect::<std::result::Result<_, _>>()?,
        computed: Vec::new(),
        rows: vec![a_use("Second")],
        returning: vec![Ident::new("id")?],
        money: Vec::new(),
    })
    .await?;
    let mut impatient_pool = zn_sql::DbConfig::install(t.app_url());
    impatient_pool.write.lock = std::time::Duration::from_millis(300);
    let quick = Db::connect(&impatient_pool).await?;
    let impatient = zn_install::Executor::new(t.owner_url(), common::app_role()?, quick);
    let once = Options {
        retry: zn_install::Retry {
            attempts: 1,
            ..zn_install::Retry::DEFAULT
        },
        ..Options::default()
    };
    let dearer = tariff_path(&path, "2.00")?;
    match impatient.run(&dearer, &[T1], &once).await {
        Err(zn_install::InstallError::Db { step, error }) => {
            assert_eq!(error.sqlstate(), Some("55P03"), "{step}: {error}");
            assert_eq!(step, "reading the shipped tariff:rate records");
        }
        other => {
            return Err(format!("expected the load to wait for the use, got {other:?}").into());
        }
    }
    open.commit().await?;
    executor.run(&dearer, &[T1], &Options::default()).await?;
    let two = || vec![Some(common::dec("2.00"))];
    assert_eq!(
        rows(t.db(), T1, &uses, &["paid"]).await?,
        [two(), two()],
        "both uses hold the shipped amount"
    );
    Ok(())
}

/// The tenant edits a shipped record while the load waits for it: the load judges the record as the edit
/// left it and keeps the tenant's value.
#[tokio::test]
async fn an_edit_a_shipped_change_waited_for_stays() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let first = atlas_path(&path, &currencies("Euro", "Dollar", None))?;
    let outcome = executor.run(&first, &[T1], &Options::default()).await?;
    let money = table(&outcome, "atlas:currency")?;
    let eur = currency(t.db(), &outcome, "eur").await?;
    let edit = t.db().begin(T1).await?;
    edit.update(&Update {
        tenant: T1,
        from: TableRef {
            table: Ident::new(&money)?,
            alias: Ident::new("t")?,
        },
        columns: vec![Ident::new("name")?],
        computed: Vec::new(),
        rows: vec![(eur, vec![Some(txt("Mine"))])],
        filter: zn_sql::query::Cond::True,
        old: Vec::new(),
        money: Vec::new(),
    })
    .await?;
    let modules = atlas_path(&path, &currencies("Euro (EU)", "Dollar", None))?;
    let options = Options::default();
    let commits = async {
        until_a_session_waits(&t).await?;
        edit.commit().await?;
        common::Result::Ok(())
    };
    let (ran, committed) = tokio::join!(executor.run(&modules, &[T1], &options), commits);
    committed?;
    let data = ran?.tenants[0].data;
    assert_eq!((data.updated, data.kept), (0, 1), "{data:?}");
    let names = rows(t.db(), T1, &money, &["id", "name"]).await?;
    assert!(
        names.contains(&vec![Some(int(eur)), Some(txt("Mine"))]),
        "{names:?}"
    );
    Ok(())
}

/// Resolves once a session of `t` waits for a row another transaction holds; a hang guard of 3,000 looks.
async fn until_a_session_waits(t: &zn_testkit::TestDb) -> Result {
    let owner = zn_sql::admin::Admin::connect(t.owner_url()).await?;
    for _ in 0..3_000 {
        let seen = owner
            .script(
                "DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_locks l JOIN pg_stat_activity a \
                 ON a.pid = l.pid WHERE a.datname = current_database() AND NOT l.granted \
                 AND l.locktype = 'transactionid') THEN RAISE EXCEPTION 'none'; END IF; END $$",
            )
            .await;
        if seen.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    Err("nothing ever waited for the row".into())
}
