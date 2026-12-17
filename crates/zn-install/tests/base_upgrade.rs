//! Module `base` upgraded over its previous release with data, against Postgres 18 as `zn_app`
//! (SDK-12): 0.1.0 is the committed module less what 0.2.0 added (the unit fields `base` and
//! `base_of`, the constraints `base_unique`, `base_factor` and `login_sign_in_form`, the rule
//! `themselves`, the shipped `base` flags). The upgrade backfills `base_of` for every unit, ships the
//! six base units (whose factor 1 passes the logic constraint `base_factor`), keeps a stored login
//! that is not in the sign-in form (a logic constraint holds from a row's next write), and afterwards
//! the database refuses a second base unit of a category. A second run changes nothing.

mod common;

use std::path::{Path, PathBuf};

use common::{Result, T1, T2, database, insert, int, rows, run, txt};
use serde_json::{Value as Json, json};
use zn_install::shipped::record_id;
use zn_sql::query::Value;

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
    drop_named(
        &mut unit["constraints"],
        "name",
        &["base_unique", "base_factor"],
    )?;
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

#[tokio::test]
async fn base_upgrades_over_its_previous_release_with_data() -> Result {
    let (t, executor) = database().await?;
    let path = common::ModulePath::new()?;

    // 0.1.0, then a user whose stored login is not in the sign-in form, as 0.1.0 allowed.
    base_before(path.path())?;
    let before = run(&executor, &path.load()?).await?;
    assert_eq!(before.held, [], "0.1.0 installs");
    let users = table(&before, "base:user")?;
    let name = column(&before, "base:user", "name")?;
    let login = column(&before, "base:user", "login")?;
    let ann = insert(
        t.db(),
        T1,
        &users,
        &[&name, &login],
        vec![vec![Some(txt("Ann")), Some(txt("Ann@Example.TEST"))]],
    )
    .await?;

    // 0.2.0 over it.
    std::fs::remove_dir_all(path.path().join("base"))?;
    copy_base(path.path())?;
    let modules = path.load()?;
    let after = run(&executor, &modules).await?;
    assert_eq!(after.held, [], "the upgrade holds no tenant");
    for report in &after.tenants {
        assert_eq!(report.modules, ["base"], "{report:?}");
        assert_eq!(
            (report.data.created, report.data.updated, report.data.kept),
            (0, 6, 0),
            "the six base units get their flag, nothing else changes: {report:?}"
        );
    }

    every_unit_has_its_base_of(t.db(), &after).await?;

    // The stored login is kept: the new check holds from that row's next write of the login.
    let kept = rows(t.db(), T1, &users, &["id", &login]).await?;
    assert!(
        kept.iter().any(
            |r| r.first().cloned().flatten() == ann.first().copied().map(int)
                && r.get(1).cloned().flatten() == Some(txt("Ann@Example.TEST"))
        ),
        "{kept:?}"
    );

    a_second_base_unit_is_refused(t.db(), &after).await?;

    // A second run of the same release changes nothing.
    let again = run(&executor, &modules).await?;
    assert_eq!((again.tenants.len(), again.skipped, again.ran), (0, 2, 0));
    Ok(())
}

/// Every unit has `base_of`: its category for the six shipped base units, empty for the others.
async fn every_unit_has_its_base_of(db: &zn_sql::Db, after: &zn_install::Outcome) -> Result {
    let units = table(after, "base:unit")?;
    let cols = ["base", "base_of", "category", "factor"]
        .into_iter()
        .map(|f| column(after, "base:unit", f))
        .collect::<Result<Vec<_>>>()?;
    let cols: Vec<&str> = cols.iter().map(String::as_str).collect();
    let base_ids = [
        "unit",
        "kilogram",
        "metre",
        "square_metre",
        "litre",
        "second",
    ];
    for tenant in [T1, T2] {
        let mut bases = Vec::new();
        for key in base_ids {
            bases.push(
                record_id(db, &after.registry, tenant, "base:unit", key)
                    .await?
                    .ok_or("a base unit is missing")?,
            );
        }
        let found = rows(db, tenant, &units, &[&["id"], cols.as_slice()].concat()).await?;
        assert_eq!(found.len(), 29);
        for row in &found {
            let id = match row.first() {
                Some(Some(Value::Int(id))) => *id,
                other => return Err(format!("id {other:?}").into()),
            };
            let get = |i: usize| row.get(i).cloned().flatten();
            if bases.contains(&id) {
                assert_eq!(get(1), Some(Value::Bool(true)), "unit {id}");
                assert_eq!(get(2), get(3), "unit {id}: base_of is its category");
            } else {
                assert_eq!(get(1), Some(Value::Bool(false)), "unit {id}");
                assert_eq!(get(2), None, "unit {id}: not a base unit");
            }
        }
    }
    Ok(())
}

/// The database refuses a second base unit of a category and takes any number of other units
/// (these trusted inserts skip the compute and the logic constraints, so they name `base_of`).
async fn a_second_base_unit_is_refused(db: &zn_sql::Db, after: &zn_install::Outcome) -> Result {
    let units = table(after, "base:unit")?;
    let weight = record_id(db, &after.registry, T1, "base:unit_category", "weight")
        .await?
        .ok_or("no weight")?;
    let unit_cols = [
        "name", "symbol", "category", "factor", "decimals", "base", "base_of",
    ]
    .into_iter()
    .map(|f| column(after, "base:unit", f))
    .collect::<Result<Vec<_>>>()?;
    let unit_cols: Vec<&str> = unit_cols.iter().map(String::as_str).collect();
    let unit = |symbol: &str, factor: &str, base_of: Option<i64>| {
        vec![
            Some(txt(symbol)),
            Some(txt(symbol)),
            Some(int(weight)),
            Some(Value::Decimal(factor.to_owned())),
            Some(int(0)),
            Some(Value::Bool(base_of.is_some())),
            base_of.map(int),
        ]
    };
    let second = insert(
        db,
        T1,
        &units,
        &unit_cols,
        vec![unit("st", "1", Some(weight))],
    )
    .await
    .err()
    .ok_or("a second base unit of weight was stored")?;
    assert_eq!(
        sqlstate(second.as_ref()).as_deref(),
        Some("23505"),
        "{second}"
    );
    // Other units, also with the factor 1, leave base_of empty and still go in, any number of them.
    insert(
        db,
        T1,
        &units,
        &unit_cols,
        vec![unit("kg2", "1", None), unit("kg3", "1", None)],
    )
    .await?;
    Ok(())
}
