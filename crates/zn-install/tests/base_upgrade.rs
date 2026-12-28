//! Module `base` upgraded over its previous release with data, against Postgres 18 as `zn_app`
//! (SDK-12): 0.1.0 is the committed module less what 0.2.0 added (the unit fields `base` and
//! `base_of`, the constraints `base_unique` and `login_sign_in_form`, the rule `themselves`, the
//! shipped `base` flags). The upgrade ships the six base units and backfills `base_of` for every
//! unit; it keeps a stored login that is not in the sign-in form (a logic constraint holds from a
//! row's next write). A tenant that rebased a category (gram 1, kilogram 1000) upgrades too: its
//! kilogram is marked base but is not the base unit while its factor is not 1. A tenant that moved
//! metre into weight beside kilogram is held (`ZN-M160`: the database refuses the computed
//! `base_of` of a second base unit of weight) while the other upgrades, and the run after its data
//! is fixed moves it. Afterwards the database refuses a
//! second base unit of a category, and a second run changes nothing.
//!
//! The derived 0.1.0 also carries what 0.3.0 added (the company's brand fields and checks, the
//! public partials), so this test does not add them to a database: the file column's DDL on a
//! `base_company` that holds data is covered by the upgrade gate (RO2).

mod common;

use std::path::{Path, PathBuf};

use common::{Result, T1, T2, database, dec, insert, int, rows, run, txt};
use serde_json::{Value as Json, json};
use zn_install::shipped::record_id;
use zn_sql::Ident;
use zn_sql::query::{Cond, TableRef, TenantId, Update, Value};

/// The units 0.2.0 ships as their category's base unit.
const BASE_UNITS: [&str; 6] = [
    "unit",
    "kilogram",
    "metre",
    "square_metre",
    "litre",
    "second",
];

fn modules_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../modules")
}

/// Copies the committed module `base` (built files, data, schema lock) to `to/base`.
fn copy_base(to: &Path) -> Result<PathBuf> {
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
    Ok(dir)
}

fn read(path: &Path) -> Result<Json> {
    Ok(serde_json::from_str(&std::fs::read_to_string(path)?)?)
}

fn write(path: &Path, json: &Json) -> Result {
    std::fs::write(path, serde_json::to_string_pretty(json)?)?;
    Ok(())
}

/// The model `id` of a manifest's `models`.
fn model<'m>(manifest: &'m mut Json, id: &str) -> Result<&'m mut Json> {
    manifest["models"]
        .as_array_mut()
        .ok_or("no models")?
        .iter_mut()
        .find(|m| m["id"] == id)
        .ok_or_else(|| format!("no model {id}").into())
}

/// Drops the entries of `list` whose `key` is one of `names`; fails when one is missing.
fn drop_named(list: &mut Json, key: &str, names: &[&str]) -> Result {
    let items = list.as_array_mut().ok_or("not a list")?;
    let before = items.len();
    items.retain(|i| !names.iter().any(|n| i[key] == *n));
    if before - items.len() != names.len() {
        return Err(format!("not every one of {names:?} was there").into());
    }
    Ok(())
}

/// Writes base 0.1.0 to `to/base`: the committed module less what SDK-12 added.
fn base_before(to: &Path) -> Result {
    let dir = copy_base(to)?;
    let path = dir.join("dist/manifest.json");
    let mut manifest = read(&path)?;
    manifest["module"]["version"] = json!("0.1.0");
    let unit = model(&mut manifest, "base:unit")?;
    drop_named(&mut unit["fields"], "name", &["base", "base_of"])?;
    drop_named(&mut unit["constraints"], "name", &["base_unique"])?;
    let user = model(&mut manifest, "base:user")?;
    drop_named(&mut user["constraints"], "name", &["login_sign_in_form"])?;
    drop_named(&mut manifest["rules"], "name", &["themselves"])?;
    write(&path, &manifest)?;

    let path = dir.join("schema.lock.json");
    let mut lock = read(&path)?;
    let fields = lock["models"]["base:unit"]["fields"]
        .as_object_mut()
        .ok_or("no unit fields in the lock")?;
    for name in ["base", "base_of"] {
        fields.remove(name).ok_or("the lock has no new field")?;
    }
    write(&path, &lock)?;

    let path = dir.join("data/unit.json");
    let mut units = read(&path)?;
    let mut flagged = 0;
    for record in units["records"].as_array_mut().ok_or("no unit records")? {
        let values = record["values"].as_object_mut().ok_or("no values")?;
        flagged += usize::from(values.remove("base").is_some());
    }
    assert_eq!(flagged, 6, "0.2.0 ships six base units");
    write(&path, &units)
}

/// The physical column of `field` of `model`.
fn column(outcome: &zn_install::Outcome, model: &str, field: &str) -> Result<String> {
    Ok(outcome
        .registry
        .model(model)
        .and_then(|m| m.field(field))
        .and_then(|f| f.column())
        .ok_or_else(|| format!("no column for {model}.{field}"))?
        .as_str()
        .to_owned())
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

/// The SQLSTATE of a refused insert.
fn sqlstate(e: &(dyn std::error::Error + 'static)) -> Option<String> {
    e.downcast_ref::<zn_sql::DbError>()
        .and_then(|d| d.sqlstate().map(str::to_owned))
}

/// Sets `column` of shipped record `key` of `model` in `tenant`, as a tenant's own edit would.
async fn set(
    db: &zn_sql::Db,
    outcome: &zn_install::Outcome,
    tenant: TenantId,
    (model, key): (&str, &str),
    field: &str,
    value: Value,
) -> Result {
    let id = record_id(db, &outcome.registry, tenant, model, key)
        .await?
        .ok_or_else(|| format!("no {key}"))?;
    let tx = db.begin(tenant).await?;
    tx.update(&Update {
        tenant,
        from: TableRef {
            table: Ident::new(&table(outcome, model)?)?,
            alias: Ident::new("t")?,
        },
        columns: vec![Ident::new(&column(outcome, model, field)?)?],
        computed: Vec::new(),
        rows: vec![(id, vec![Some(value)])],
        filter: Cond::True,
        old: Vec::new(),
        money: Vec::new(),
    })
    .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn base_upgrades_over_its_previous_release_with_data() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;

    // 0.1.0, then each tenant's own edits (tenants_edit).
    base_before(path.path())?;
    let before = run(&executor, &path.load()?).await?;
    assert_eq!(before.held, [], "0.1.0 installs");
    let (users, login, ann) = tenants_edit(t.db(), &before).await?;

    // The committed release (0.2.0 and later) over it: T1 is held, T2 upgrades.
    std::fs::remove_dir_all(path.path().join("base"))?;
    copy_base(path.path())?;
    let modules = path.load()?;
    let after = run(&executor, &modules).await?;
    let held: Vec<(TenantId, &str)> = after
        .held
        .iter()
        .map(|h| (h.tenant, h.code.as_str()))
        .collect();
    assert_eq!(held, [(T1, "ZN-M160")], "{:?}", after.held);
    let moved: Vec<TenantId> = after.tenants.iter().map(|r| r.tenant).collect();
    assert_eq!(moved, [T2]);
    for report in &after.tenants {
        assert_eq!(report.modules, ["base"], "{report:?}");
        assert_eq!(
            (report.data.created, report.data.updated, report.data.kept),
            (0, 6, 0),
            "the six base units get their flag, nothing else changes: {report:?}"
        );
    }
    // T2's kilogram is marked base but its factor is 1000: weight has no base unit there.
    units_have_their_base_of(t.db(), &after, T2, &["kilogram"]).await?;

    // The stored login is kept: the new check holds from that row's next write of the login.
    let kept = rows(t.db(), T2, &users, &["id", &login]).await?;
    assert!(
        kept.iter().any(
            |r| r.first().cloned().flatten() == ann.first().copied().map(int)
                && r.get(1).cloned().flatten() == Some(txt("Ann@Example.TEST"))
        ),
        "{kept:?}"
    );

    // T1's data fixed (metre back in length), the next run moves it and ends the hold.
    let length = record_id(t.db(), &after.registry, T1, "base:unit_category", "length")
        .await?
        .ok_or("no length")?;
    set(
        t.db(),
        &after,
        T1,
        ("base:unit", "metre"),
        "category",
        int(length),
    )
    .await?;
    let fixed = run(&executor, &modules).await?;
    assert_eq!(
        (fixed.held.len(), fixed.holds.len()),
        (0, 0),
        "{:?}",
        fixed.holds
    );
    let moved: Vec<TenantId> = fixed.tenants.iter().map(|r| r.tenant).collect();
    assert_eq!(moved, [T1]);
    units_have_their_base_of(t.db(), &fixed, T1, &[]).await?;

    a_second_base_unit_is_refused(t.db(), &fixed).await?;

    // A second run of the same release changes nothing.
    let again = run(&executor, &modules).await?;
    assert_eq!((again.tenants.len(), again.skipped, again.ran), (0, 2, 0));
    Ok(())
}

/// In `tenant`, every shipped base unit is marked base and is its category's base unit (`base_of`)
/// unless named in `not_base`; every other unit is neither.
async fn units_have_their_base_of(
    db: &zn_sql::Db,
    outcome: &zn_install::Outcome,
    tenant: TenantId,
    not_base: &[&str],
) -> Result {
    let units = table(outcome, "base:unit")?;
    let cols = ["id", "base", "base_of", "category"]
        .into_iter()
        .map(|f| {
            if f == "id" {
                Ok("id".to_owned())
            } else {
                column(outcome, "base:unit", f)
            }
        })
        .collect::<Result<Vec<_>>>()?;
    let cols: Vec<&str> = cols.iter().map(String::as_str).collect();
    let mut bases = Vec::new();
    for key in BASE_UNITS {
        let id = record_id(db, &outcome.registry, tenant, "base:unit", key)
            .await?
            .ok_or("a base unit is missing")?;
        bases.push((id, not_base.contains(&key)));
    }
    let found = rows(db, tenant, &units, &cols).await?;
    assert_eq!(found.len(), 29);
    for row in &found {
        let get = |i: usize| row.get(i).cloned().flatten();
        let Some(Value::Int(id)) = get(0) else {
            return Err(format!("id {row:?}").into());
        };
        match bases.iter().find(|(b, _)| *b == id) {
            Some((_, false)) => {
                assert_eq!(get(1), Some(Value::Bool(true)), "unit {id}");
                assert_eq!(get(2), get(3), "unit {id}: base_of is its category");
            }
            Some((_, true)) => {
                assert_eq!(get(1), Some(Value::Bool(true)), "unit {id}");
                assert_eq!(get(2), None, "unit {id}: marked base, factor not 1");
            }
            None => {
                assert_eq!(get(1), Some(Value::Bool(false)), "unit {id}");
                assert_eq!(get(2), None, "unit {id}: not a base unit");
            }
        }
    }
    Ok(())
}

/// The database refuses a second base unit of a category and takes any number of other units
/// (these trusted inserts skip the compute, so they name `base_of` themselves).
async fn a_second_base_unit_is_refused(db: &zn_sql::Db, outcome: &zn_install::Outcome) -> Result {
    let units = table(outcome, "base:unit")?;
    let weight = record_id(db, &outcome.registry, T1, "base:unit_category", "weight")
        .await?
        .ok_or("no weight")?;
    let cols = [
        "name", "symbol", "category", "factor", "decimals", "base", "base_of",
    ]
    .into_iter()
    .map(|f| column(outcome, "base:unit", f))
    .collect::<Result<Vec<_>>>()?;
    let cols: Vec<&str> = cols.iter().map(String::as_str).collect();
    let unit = |symbol: &str, base_of: Option<i64>| {
        vec![
            Some(txt(symbol)),
            Some(txt(symbol)),
            Some(int(weight)),
            Some(dec("1")),
            Some(int(0)),
            Some(Value::Bool(base_of.is_some())),
            base_of.map(int),
        ]
    };
    let second = insert(db, T1, &units, &cols, vec![unit("st", Some(weight))])
        .await
        .err()
        .ok_or("a second base unit of weight was stored")?;
    assert_eq!(
        sqlstate(second.as_ref()).as_deref(),
        Some("23505"),
        "{second}"
    );
    insert(
        db,
        T1,
        &units,
        &cols,
        vec![unit("kg2", None), unit("kg3", None)],
    )
    .await?;
    Ok(())
}

/// Each tenant's own data as 0.1.0 allowed: in T1 metre moved into weight (beside kilogram, both
/// factor 1); in T2 weight rebased on the gram and a user whose stored login is not in the
/// sign-in form. Returns the user table, its login column and the user's id.
async fn tenants_edit(
    db: &zn_sql::Db,
    before: &zn_install::Outcome,
) -> Result<(String, String, Vec<i64>)> {
    let weight_t1 = record_id(db, &before.registry, T1, "base:unit_category", "weight")
        .await?
        .ok_or("no weight")?;
    set(
        db,
        before,
        T1,
        ("base:unit", "metre"),
        "category",
        int(weight_t1),
    )
    .await?;
    set(db, before, T2, ("base:unit", "gram"), "factor", dec("1")).await?;
    set(
        db,
        before,
        T2,
        ("base:unit", "kilogram"),
        "factor",
        dec("1000"),
    )
    .await?;
    let users = table(before, "base:user")?;
    let name = column(before, "base:user", "name")?;
    let login = column(before, "base:user", "login")?;
    let ann = insert(
        db,
        T2,
        &users,
        &[&name, &login],
        vec![vec![Some(txt("Ann")), Some(txt("Ann@Example.TEST"))]],
    )
    .await?;
    Ok((users, login, ann))
}
