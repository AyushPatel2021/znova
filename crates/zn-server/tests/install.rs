//! Startup installs modules only through the install executor: the module on `ZN_MODULE_PATH` is
//! installed for every tenant and the registry is built from what is installed; a dev build is served
//! only on a database flagged `dev` (`ZN-H436`), and an unbuilt module stops the start.

mod common;

use std::collections::HashMap;

use common::{Result, app_role, control_role, control_url};
use serde_json::Value as Json;
use zn_engine::manifest::Manifest;
use zn_engine::physical::Catalog;
use zn_server::config::Config;
use zn_sql::control::Control;
use zn_testkit::TestDb;

const BUNDLE: &str = "export function score(b) { return { cols: { score: [] } }; }\n\
                      export function total(b) { return { cols: { total: [] } }; }\n";

/// A scratch module path, removed whatever the test's outcome.
struct ModulePath(std::path::PathBuf);

impl Drop for ModulePath {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The demo fixture as a built module in a scratch module path, with a real bundle and a lockfile.
fn module_path(disabled: &[&str]) -> Result<ModulePath> {
    let mut manifests: Vec<Json> = serde_json::from_str(common::FIXTURE)?;
    let mut demo = manifests.remove(0);
    demo["logic"]["sha256"] = Json::String(zn_install::bundle::sha256_hex(BUNDLE.as_bytes()));
    demo["module"]["disabled"] = serde_json::json!(disabled);
    let root = std::env::temp_dir().join(format!(
        "zn-server-install-{}-{}",
        std::process::id(),
        disabled.len()
    ));
    let dir = root.join("demo");
    std::fs::create_dir_all(dir.join("dist"))?;
    std::fs::write(
        dir.join("dist/manifest.json"),
        serde_json::to_string(&demo)?,
    )?;
    std::fs::write(dir.join("dist/logic.js"), BUNDLE)?;
    std::fs::write(
        dir.join("schema.lock.json"),
        r#"{"format": 1, "models": {}, "retired_models": [], "extensions": []}"#,
    )?;
    Ok(ModulePath(root))
}

fn config(db: &TestDb, path: &std::path::Path) -> Result<Config> {
    let vars: HashMap<&str, String> = [
        ("ZN_DATABASE_URL", db.app_url().to_owned()),
        ("ZN_ADMIN_DATABASE_URL", db.owner_url().to_owned()),
        ("ZN_CONTROL_DATABASE_URL", control_url(db)?),
        ("ZN_MODULE_PATH", path.display().to_string()),
        ("ZN_APP_ROLE", app_role()?.ident().as_str().to_owned()),
        (
            "ZN_CONTROL_ROLE",
            control_role()?.ident().as_str().to_owned(),
        ),
    ]
    .into_iter()
    .collect();
    Ok(Config::from_vars(|k| vars.get(k).cloned())?)
}

#[test]
fn startup_installs_the_module_path_for_every_tenant() -> Result {
    zn_sql::block_on(async {
        let db = TestDb::new("server", "SELECT 1").await?;
        let path = module_path(&[])?;
        let config = config(&db, &path.0)?;
        let lists = vec![
            zn_server::migrate::control(&config.control_role)?,
            zn_install::framework_migrations(&config.app_role)?,
        ];
        zn_server::migrate::run(&config.admin_database_url, &lists).await?;
        let control = Control::connect(&config.control_database_url).await?;
        let acme = control.create_tenant("Acme").await?;
        let first = zn_server::startup::install(&config, &control, db.db()).await?;
        assert!(first.registry.model("demo:item").is_some());
        assert!(first.release.is_some());
        assert_eq!(first.bundles.get("demo").map(String::as_str), Some(BUNDLE));
        let tx = db.db().begin(acme).await?;
        let installed = zn_install::record::installed(&tx).await?;
        tx.rollback().await?;
        assert_eq!(installed.keys().collect::<Vec<_>>(), ["demo"]);
        // Started again with nothing changed, it plans nothing.
        let again = zn_server::startup::install(&config, &control, db.db()).await?;
        assert_eq!(again.release, None);
        assert_eq!(again.registry.models().len(), first.registry.models().len());

        let unbuilt = path.0.join("other");
        std::fs::create_dir_all(&unbuilt)?;
        std::fs::write(unbuilt.join("module.ts"), "")?;
        let refused = zn_server::startup::install(&config, &control, db.db())
            .await
            .err();
        assert!(
            refused.is_some_and(|e| e.to_string().starts_with("ZN-M076")),
            "an unbuilt module stops the start"
        );
        Ok(())
    })?
}

#[test]
fn a_dev_build_is_served_only_on_a_dev_database() -> Result {
    let mut manifests: Vec<Manifest> = serde_json::from_str(common::FIXTURE)?;
    manifests[0].module.disabled = vec!["logic/unused.ts".to_owned()];
    let refused = zn_server::load_registry(&manifests, &Catalog::default(), false).err();
    assert!(
        refused
            .as_ref()
            .is_some_and(|e| e.to_string().starts_with("ZN-H436: demo")),
        "{refused:?}"
    );
    let served = zn_server::load_registry(&manifests, &Catalog::default(), true)?;
    assert!(served.has_disabled());
    manifests[0].module.disabled.clear();
    let broken = {
        let mut m = manifests.clone();
        m.push(m[0].clone());
        zn_server::load_registry(&m, &Catalog::default(), false).err()
    };
    assert!(broken.is_some_and(|e| e.to_string().starts_with("ZN-H432")));
    Ok(())
}

#[test]
fn startup_refuses_a_dev_build_on_a_database_not_flagged_dev() -> Result {
    zn_sql::block_on(async {
        let db = TestDb::new("server", "SELECT 1").await?;
        let path = module_path(&["logic/unused.ts"])?;
        let config = config(&db, &path.0)?;
        let lists = vec![
            zn_server::migrate::control(&config.control_role)?,
            zn_install::framework_migrations(&config.app_role)?,
        ];
        zn_server::migrate::run(&config.admin_database_url, &lists).await?;
        let control = Control::connect(&config.control_database_url).await?;
        let refused = zn_server::startup::install(&config, &control, db.db())
            .await
            .err();
        assert!(
            refused.is_some_and(|e| e.to_string().starts_with("ZN-M070")),
            "the executor refuses before anything is applied"
        );
        let executor =
            zn_install::Executor::new(db.owner_url(), config.app_role.clone(), db.db().clone());
        executor.mark_dev().await?;
        let installed = zn_server::startup::install(&config, &control, db.db()).await?;
        assert!(installed.registry.has_disabled());
        Ok(())
    })?
}
