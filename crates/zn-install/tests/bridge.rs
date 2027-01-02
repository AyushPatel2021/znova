//! Bridges that wait (docs/decisions.md 5 "A held bridge", #1083), against Postgres 18: a bridge
//! without its other module installs and loads its data once it is active; one that loses the module
//! keeps its columns, values and references while records are made without them; a database a
//! framework from before this left is repaired by one run; the loose columns stay listed as relaxed;
//! and the modules around it are upgraded freely.
//!
//! The fixture: `contacts` (contacts and tags), `sales` (empty: only the module the bridge waits
//! for) and the bridge `joined`, which adds to the tag a required `code` and a reference `owner`,
//! and has a model of its own with a required reference to the tag.

mod common;

use std::time::Duration;

use common::{ModulePath, Result, T1, T2, database, empty_lock, insert, int, rows, txt};
use serde_json::{Value as Json, json};
use zn_install::{Executor, InstallError, Module, Options, Outcome};
use zn_sql::admin::Admin;
use zn_sql::control::{Control, Migrator, ReleasePhase};
use zn_testkit::TestDb;

fn text(name: &str, id: u32, required: bool) -> Json {
    json!({"name": name, "stable_id": id, "label": "Text", "help": "Text",
           "type": {"kind": "string", "max": 40}, "required": required, "pii": false})
}

fn to(name: &str, id: u32, target: &str, on_delete: &str, required: bool) -> Json {
    json!({"name": name, "stable_id": id, "label": "Link", "help": "A link",
           "type": {"kind": "ref", "target": target, "on_delete": on_delete},
           "required": required})
}

fn module(name: &str, version: &str, depends: &[&str], models: &Json, extensions: &Json) -> Json {
    json!({"format": 1,
        "module": {"name": name, "version": version, "framework": "^0.1", "label": name,
                   "summary": name, "bridge": name == "joined", "depends": depends},
        "models": models, "extensions": extensions})
}

fn model(id: &str, stable_id: u32, fields: &Json) -> Json {
    json!({"id": id, "stable_id": stable_id, "label": "Record", "help": "A record",
           "display": fields[0]["name"], "fields": fields})
}

/// `contacts` at `version`, its tag called `tag`; without it when empty.
fn contacts(version: &str, tag: &str) -> Json {
    let mut models = vec![model(
        "contacts:contact",
        1,
        &json!([text("name", 1, true)]),
    )];
    if !tag.is_empty() {
        models.push(model(tag, 2, &json!([text("name", 1, true)])));
    }
    module("contacts", version, &[], &json!(models), &json!([]))
}

fn sales() -> Json {
    module("sales", "1.0.0", &["contacts"], &json!([]), &json!([]))
}

/// The bridge over the tag called `tag`, its `code` required or not.
fn joined(version: &str, tag: &str, required: bool) -> Json {
    let own = json!([text("note", 1, true), to("tag", 2, tag, "restrict", true)]);
    let added = json!([
        text("code", 1, required),
        to("owner", 2, "contacts:contact", "restrict", false),
    ]);
    module(
        "joined",
        version,
        &["contacts", "sales"],
        &json!([model("joined:link", 1, &own)]),
        &json!([{"target": tag, "fields": added}]),
    )
}

const TAG: &str = "contacts:tag";

/// A module path holding exactly `modules`.
fn path(modules: &[Json]) -> Result<(ModulePath, Vec<Module>)> {
    let path = ModulePath::new()?;
    for module in modules {
        path.write(module, None, Some(&empty_lock()))?;
    }
    let loaded = path.load()?;
    Ok((path, loaded))
}

fn options() -> Options {
    Options {
        relax_wait: Duration::ZERO,
        // `sales` leaves the module path in most tests, which is asked for.
        downgrade: true,
        ..Options::default()
    }
}

async fn run(
    executor: &Executor,
    modules: &[Json],
) -> Result<std::result::Result<Outcome, InstallError>> {
    let (_path, modules) = path(modules)?;
    Ok(executor.run(&modules, &[T1, T2], &options()).await)
}

/// [`run`] that must end well.
async fn move_to(executor: &Executor, modules: &[Json]) -> Result<Outcome> {
    Ok(run(executor, modules).await??)
}

fn all() -> [Json; 3] {
    [contacts("1.0.0", TAG), sales(), joined("1.0.0", TAG, true)]
}

fn without() -> [Json; 2] {
    [contacts("1.0.0", TAG), joined("1.0.0", TAG, true)]
}

async fn relaxed(t: &TestDb) -> Result<Vec<String>> {
    let c = Control::connect(t.owner_url()).await?;
    let listed = c.relaxed_columns(None, 100, 0, 9_000).await?.columns;
    Ok(listed
        .iter()
        .map(|c| format!("{}.{}", c.table, c.column))
        .collect())
}

/// The newest release's loose columns, as `table.column since`.
async fn loose(t: &TestDb) -> Result<Vec<String>> {
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    let newest = m.latest_releases(1).await?;
    let list = newest[0].loose.clone().unwrap_or_default();
    Ok(list
        .as_array()
        .into_iter()
        .flatten()
        .map(|l| format!("{}.{} {}", l["table"], l["column"], l["since"]).replace('"', ""))
        .collect())
}

/// Makes a tag without the bridge's `code`: refused (`23502`) while its column is `NOT NULL`.
async fn plain_tag(t: &TestDb, name: &str) -> Result<bool> {
    match insert(
        t.db(),
        T1,
        "contacts_tag",
        &["name"],
        vec![vec![Some(txt(name))]],
    )
    .await
    {
        Ok(_) => Ok(true),
        Err(e) if e.to_string().contains("23502") => Ok(false),
        Err(e) => Err(e),
    }
}

/// A contact, and a tag it owns with a code; their ids.
async fn owned_tag(t: &TestDb) -> Result<(i64, i64)> {
    let contact = vec![vec![Some(txt("Ada"))]];
    let contact = insert(t.db(), T1, "contacts_contact", &["name"], contact).await?[0];
    let tag = vec![vec![
        Some(txt("first")),
        Some(txt("c1")),
        Some(int(contact)),
    ]];
    let tag = insert(t.db(), T1, "contacts_tag", &["name", "code", "owner"], tag).await?[0];
    Ok((contact, tag))
}

/// Runs `sql` as the owner in `T1`'s name; the SQLSTATE text of its failure.
async fn refused(t: &TestDb, sql: &str) -> Result<String> {
    let owner = Admin::connect(t.owner_url()).await?;
    let tenant = format!("SET zn.tenant_id = '{}'", T1.0);
    owner.script(&tenant).await?;
    match owner.script(sql).await {
        Ok(()) => Ok(String::new()),
        Err(e) => Ok(e.to_string()),
    }
}

#[tokio::test]
async fn a_bridge_without_its_other_module_installs_and_loads_its_data_once_it_is_active() -> Result
{
    let (t, executor) = database().await?;
    let data = json!({"format": 1, "model": "joined:link", "records": []});
    let with_data = |modules: &[Json]| -> Result<(ModulePath, Vec<Module>)> {
        let (path, _) = path(modules)?;
        let dir = path.dir.join("joined/data");
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("link.json"), data.to_string())?;
        let loaded = path.load()?;
        Ok((path, loaded))
    };
    // Its file names a model that is not loaded: not checked yet, or the run would be refused.
    let (_kept, modules) = with_data(&[contacts("1.0.0", TAG), joined("1.0.0", TAG, false)])?;
    let first = executor.run(&modules, &[T1, T2], &options()).await?;
    assert_eq!(first.registry.inactive_bridges(), ["joined"]);
    assert!(
        !first
            .state
            .tables
            .iter()
            .any(|x| x.table.contains("joined")),
        "{:?}",
        first.state.tables
    );
    let entry = first
        .state
        .installed
        .iter()
        .find(|m| m.module.name == "joined")
        .ok_or("its entry is recorded")?;
    assert!(entry.models.is_empty() && entry.extensions.is_empty());
    assert!(plain_tag(&t, "one").await?);
    let again = executor.run(&modules, &[T1, T2], &options()).await?;
    assert_eq!((again.release, again.ran), (None, 0));
    // Its other module comes: its table and column are made, and its files are read.
    let (_kept, modules) =
        with_data(&[contacts("1.0.0", TAG), sales(), joined("1.0.0", TAG, false)])?;
    let active = executor.run(&modules, &[T1, T2], &options()).await?;
    assert!(active.registry.inactive_bridges().is_empty());
    assert!(active.state.tables.iter().any(|x| x.table == "joined_link"));
    assert_eq!(rows(t.db(), T1, "contacts_tag", &["code"]).await?, [[None]]);
    Ok(())
}

#[tokio::test]
async fn a_held_bridge_keeps_its_columns_values_and_references_until_it_returns() -> Result {
    let (t, executor) = database().await?;
    move_to(&executor, &all()).await?;
    let (contact, tag) = owned_tag(&t).await?;
    assert!(!plain_tag(&t, "early").await?, "its code is required");

    let held = move_to(&executor, &without()).await?;
    let release = held.release.ok_or("a release")?;
    assert_eq!(held.ran, 1, "{:?}", held.plan.steps);
    assert_eq!(relaxed(&t).await?, ["contacts_tag.code"]);
    assert!(plain_tag(&t, "late").await?, "records are made without it");
    let kept = rows(t.db(), T1, "contacts_tag", &["code", "owner"]).await?;
    assert_eq!(
        kept,
        [vec![Some(txt("c1")), Some(int(contact))], vec![None, None]]
    );
    // Its reference still holds: the contact cannot go while the tag names it.
    let said = refused(
        &t,
        &format!("DELETE FROM contacts_contact WHERE id = {contact}"),
    )
    .await?;
    assert!(said.contains("23503") || said.contains("23001"), "{said}");
    let again = move_to(&executor, &without()).await?;
    assert_eq!((again.release, again.ran), (None, 0), "nothing twice");

    let back = move_to(&executor, &all()).await?;
    assert_eq!(back.ran, 0, "{:?}", back.plan.steps);
    assert!(
        back.plan.warnings.iter().any(|w| w.code == "ZN-M280"),
        "{:?}",
        back.plan.warnings
    );
    let values = rows(t.db(), T1, "contacts_tag", &["id", "code"]).await?;
    assert_eq!(values[0], [Some(int(tag)), Some(txt("c1"))]);
    // Still loose, with the release that made it so.
    assert_eq!(loose(&t).await?, [format!("contacts_tag.code {release}")]);
    assert_eq!(relaxed(&t).await?, ["contacts_tag.code"]);
    Ok(())
}

/// The database a framework from before held bridges leaves with `modules`: every module planned as
/// listed, a waiting bridge too, the release expanded and recorded without its steps and without
/// the columns it did not know.
async fn as_before(t: &TestDb, modules: &[Json]) -> Result {
    let (_path, loaded) = path(modules)?;
    let target: Vec<_> = loaded.iter().map(|m| m.manifest.clone()).collect();
    let (catalog, retired) = (
        zn_engine::physical::Catalog::default(),
        zn_install::source::retired(&loaded),
    );
    let role = common::app_role()?;
    let plan = zn_schema::plan(&zn_schema::PlanInput {
        path_indexes: Some(&std::collections::BTreeSet::new()),
        bridges: zn_schema::Bridges::AsListed,
        ..zn_schema::PlanInput::new(&[], &catalog, &target, &retired, &role)
    })?;
    let m = Migrator::connect(t.owner_url(), 2000).await?;
    for step in &plan.steps {
        m.apply_op(&step.op).await?;
    }
    let state = zn_install::release::State::default().next(
        &target,
        zn_schema::installed_after(&[], &target),
        &retired,
        &plan.catalog,
    );
    let sha = zn_install::plan_sha256(&plan);
    let id = m
        .insert_release(ReleasePhase::Expanded, &sha, state.to_json()?)
        .await?;
    m.set_relaxed_mark(id, 0).await?;
    Admin::connect(t.owner_url())
        .await?
        .script("UPDATE zn_schema_release SET numbered_indexes = true, ids_always = true")
        .await?;
    Ok(())
}

#[tokio::test]
async fn a_database_of_the_release_before_is_repaired_by_its_own_target() -> Result {
    let (t, executor) = database().await?;
    as_before(&t, &without()).await?;
    assert!(!plain_tag(&t, "one").await?, "nobody can make a tag");
    // No tenant finished that release, so the first run moves them and plans nothing.
    let walk = move_to(&executor, &without()).await?;
    assert_eq!((walk.release, walk.contracted), (None, None));
    // The next contracts it, planned again as it was listed (another plan would be `ZN-M079`), and
    // frees the column as a release of its own.
    let repaired = move_to(&executor, &without()).await?;
    assert_eq!((repaired.contracted, repaired.ran), (Some(1), 1));
    assert!(repaired.release.is_some());
    assert!(plain_tag(&t, "two").await?);
    let after = move_to(&executor, &without()).await?;
    assert_eq!((after.release, after.ran), (None, 0), "nothing is left");
    // And its module may come: what it holds is there already.
    let back = move_to(&executor, &all()).await?;
    assert_eq!(back.ran, 0, "{:?}", back.plan.steps);
    Ok(())
}

#[tokio::test]
async fn the_loose_columns_stay_listed_until_their_field_is_optional() -> Result {
    let (t, executor) = database().await?;
    move_to(&executor, &all()).await?;
    move_to(&executor, &without()).await?;
    // Its contract keeps them, and so does the one of the release after.
    let (_path, modules) = path(&without())?;
    let contract = Options {
        contract: true,
        ..options()
    };
    let closed = executor.run(&modules, &[T1, T2], &contract).await?;
    assert!(closed.contracted.is_some());
    assert_eq!(relaxed(&t).await?, ["contacts_tag.code"]);
    // An older framework empties the list with its contract. The next run of this one lists them
    // again, although it has nothing else to do.
    let owner = Admin::connect(t.owner_url()).await?;
    owner.script("DELETE FROM zn_relaxed_column").await?;
    let again = executor.run(&modules, &[T1, T2], &contract).await?;
    assert_eq!(again.release, None);
    assert_eq!(relaxed(&t).await?, ["contacts_tag.code"]);
    // Optional from its return on: no step, and with that release's contract nothing is listed.
    let optional = [contacts("1.0.0", TAG), sales(), joined("1.1.0", TAG, false)];
    let back = move_to(&executor, &optional).await?;
    assert_eq!(back.ran, 0, "{:?}", back.plan.steps);
    assert_eq!(loose(&t).await?, [] as [String; 0]);
    assert_eq!(
        relaxed(&t).await?,
        ["contacts_tag.code"],
        "the release before still takes it as required"
    );
    let (_path, modules) = path(&optional)?;
    executor.run(&modules, &[T1, T2], &contract).await?;
    assert_eq!(relaxed(&t).await?, [] as [String; 0]);
    Ok(())
}

#[tokio::test]
async fn what_changes_around_a_held_bridge_changes_freely() -> Result {
    let (t, executor) = database().await?;
    move_to(&executor, &all()).await?;
    owned_tag(&t).await?;
    move_to(&executor, &without()).await?;
    // The model it extends gets another name while it waits; on the return its manifest follows.
    let label = "contacts:label";
    move_to(
        &executor,
        &[contacts("1.1.0", label), joined("1.0.0", TAG, true)],
    )
    .await?;
    let back = move_to(
        &executor,
        &[
            contacts("1.1.0", label),
            sales(),
            joined("1.1.0", label, true),
        ],
    )
    .await?;
    assert_eq!(back.ran, 0, "{:?}", back.plan.steps);
    let code = rows(t.db(), T1, "contacts_tag", &["code"]).await?;
    assert_eq!(code, [[Some(txt("c1"))]]);
    // It waits again and the model goes: later upgrades of another module stay free.
    move_to(
        &executor,
        &[contacts("1.1.0", label), joined("1.1.0", label, true)],
    )
    .await?;
    for version in ["1.2.0", "1.3.0"] {
        move_to(
            &executor,
            &[contacts(version, ""), joined("1.1.0", label, true)],
        )
        .await?;
    }
    assert_eq!(loose(&t).await?, [] as [String; 0]);
    Ok(())
}

#[tokio::test]
async fn taking_a_bridge_off_the_module_path_asks_only_when_it_holds_something() -> Result {
    let asked = |outcome: std::result::Result<Outcome, InstallError>| match outcome {
        Err(InstallError::Removed { modules }) => modules,
        other => panic!("{other:?}"),
    };
    let alone = [contacts("1.0.0", TAG)];
    let plain = Options {
        downgrade: false,
        ..options()
    };
    // Never active: gone without a word.
    let (_t, executor) = database().await?;
    move_to(&executor, &without()).await?;
    let (_path, modules) = path(&alone)?;
    let gone = executor.run(&modules, &[T1, T2], &plain).await?;
    assert_eq!(gone.ran, 0);
    // Held: a removal, and then it is retired as any module.
    let (t, executor) = database().await?;
    move_to(&executor, &all()).await?;
    move_to(&executor, &without()).await?;
    assert_eq!(
        asked(executor.run(&modules, &[T1, T2], &plain).await),
        ["joined"]
    );
    move_to(&executor, &alone).await?;
    assert_eq!(loose(&t).await?, [] as [String; 0]);
    Ok(())
}
