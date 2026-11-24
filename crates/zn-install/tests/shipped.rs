//! Shipped data against Postgres 18, as `zn_app`: module `base` loads its reference data into every
//! tenant; an upgrade writes a changed shipment only where the tenant left the field as shipped,
//! creates new keys, retires vanished ones and never recreates what a tenant deleted; `demo/` loads
//! only when asked; the principal model is refused before anything is applied; a logic constraint
//! (run in `QuickJS`) or a unique value the tenant already holds stops the load.

mod common;

use std::path::{Path, PathBuf};

use common::{Result, T1, T2, database, empty_lock, int, people, rows, run, txt};
use serde_json::{Value as Json, json};
use zn_engine::registry::Storage;
use zn_install::shipped::{Loaded, record_id};
use zn_install::{Module, Options};
use zn_sql::query::{Insert, TableRef, TenantId, Update, Value};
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
        rows: vec![(id, vec![Some(txt(value))])],
        filter: zn_sql::query::Cond::True,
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
            retired: 1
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
async fn a_unique_value_the_tenant_already_holds_stops_the_load() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;
    let modules = atlas_path(&path, &currencies("Euro", "Dollar", None))?;
    let outcome = executor.run(&modules, &[T1], &Options::default()).await?;
    let money = table(&outcome, "atlas:currency")?;
    let tx = t.db().begin(T1).await?;
    tx.insert(&Insert {
        tenant: T1,
        table: Ident::new(&money)?,
        columns: vec![
            Ident::new("code")?,
            Ident::new("name")?,
            Ident::new("decimals")?,
        ],
        rows: vec![vec![Some(txt("CHF")), Some(txt("Franc")), Some(int(2))]],
        returning: vec![],
    })
    .await?;
    tx.commit().await?;
    let modules = atlas_path(&path, &currencies("Euro", "Dollar", Some(("chf", "CHF"))))?;
    let err = executor
        .run(&modules, &[T1], &Options::default())
        .await
        .err()
        .ok_or("the load went through")?;
    assert_eq!(err.code(), "ZN-M090", "{err}");
    assert!(
        err.to_string().contains("atlas:currency record(s) chf"),
        "{err}"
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
    let err = run(&executor, &path.load()?)
        .await
        .err()
        .ok_or("the load went through")?;
    assert_eq!(err.code(), "ZN-M089", "{err}");
    assert!(
        err.to_string()
            .contains("base:currency eur: breaks code_format"),
        "{err}"
    );
    let outcome = executor.installed().await?.0;
    assert!(!outcome.target.is_empty(), "the schema is in place");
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
