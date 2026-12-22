//! Shared setup of the database tests: a fresh database the way a deployment has it, the
//! environment `zn` reads, an in-process `zn`, and the server state over what is installed.
#![allow(dead_code, reason = "each test file uses a different subset")]

use std::collections::BTreeMap;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use zn_auth::{Auth, AuthConfig};
use zn_cli::{Env, Io};
use zn_server::config::Config;
use zn_server::principal::Principals;
use zn_server::state::AppState;
use zn_sql::control::Control;
use zn_testkit::TestDb;

pub type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

pub fn role(var: &str, default: &str) -> String {
    std::env::var(var).unwrap_or_else(|_| default.to_owned())
}

/// The repository's `modules/` folder, the module path of these tests.
pub fn modules() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../modules")
}

/// A fresh database without zn-testkit's default privileges for the application role, which a
/// deployment never sets: without them the control tables stay out of its reach.
pub async fn database() -> Result<TestDb> {
    let db = TestDb::new("cli", "SELECT 1").await?;
    let app = role("ZN_TEST_PG_APP", "zn_app");
    zn_sql::admin::Admin::connect(db.owner_url())
        .await?
        .script(&format!(
            "ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON TABLES FROM \"{app}\";\
             ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON SEQUENCES FROM \"{app}\""
        ))
        .await?;
    Ok(db)
}

/// The environment `zn` sees: the test database's three connection strings and the module path.
pub fn env(db: &TestDb, path: &Path) -> Result<Env> {
    let app = role("ZN_TEST_PG_APP", "zn_app");
    let control = role("ZN_TEST_PG_CONTROL", "zn_control");
    let user = format!("user={app}");
    if !db.app_url().contains(&user) {
        return Err(format!("no {user} in the application connection string").into());
    }
    let vars: BTreeMap<String, String> = [
        ("ZN_DATABASE_URL", db.app_url().to_owned()),
        ("ZN_ADMIN_DATABASE_URL", db.owner_url().to_owned()),
        (
            "ZN_CONTROL_DATABASE_URL",
            db.app_url().replacen(&user, &format!("user={control}"), 1),
        ),
        ("ZN_MODULE_PATH", path.display().to_string()),
        // No breached list in tests, on purpose (decisions 7.9 "Where it ships").
        ("ZN_BREACHED_FILE", "off".to_owned()),
        ("ZN_APP_ROLE", app),
        ("ZN_CONTROL_ROLE", control),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    Ok(Env::new(path.to_path_buf(), vars))
}

/// Runs `zn args`; returns the status, stdout and stderr.
pub async fn zn(args: &[&str], env: &Env) -> (u8, String, String) {
    let args: Vec<String> = args.iter().map(|&a| a.to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = {
        let mut io = Io {
            out: &mut out,
            err: &mut err,
        };
        zn_cli::run(&args, env, &mut io).await
    };
    (
        status,
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    )
}

/// The control connection of `env`.
pub async fn control(env: &Env) -> Result<Control> {
    let config = Config::from_vars(|k| env.var(k))?;
    Ok(Control::connect(&config.control_database_url).await?)
}

/// The server state over what is installed and its auth service, as `zn serve` builds them.
pub async fn server(env: &Env) -> Result<(AppState, Auth<Principals>)> {
    let config = Config::from_vars(|k| env.var(k))?;
    let control = Control::connect(&config.control_database_url).await?;
    let db = zn_sql::Db::connect(&zn_sql::DbConfig::new(config.database_url.clone())).await?;
    let owner = config
        .admin_database_url
        .clone()
        .ok_or("ZN_ADMIN_DATABASE_URL is set in these tests")?;
    let installed = zn_server::startup::install(&config, &owner, &control, &db).await?;
    let (registry, bundles, holds) = (installed.registry, installed.bundles, installed.holds);
    let (registry, runtime) = tokio::task::spawn_blocking(move || {
        zn_logic::Runtime::new(zn_runtime::PoolConfig::default(), &registry, &bundles)
            .map(|r| (registry, Arc::new(r)))
    })
    .await??;
    let state = AppState::with_logic(
        db.clone(),
        control,
        registry,
        Duration::ZERO,
        runtime,
        holds,
    );
    let source = Principals::new(state.clone()).ok_or("no module declares the principal")?;
    // No breached list in tests, on purpose (decisions 7.9 "Where it ships").
    let config = AuthConfig {
        breached: zn_auth::BreachedFile::Off,
        ..AuthConfig::default()
    };
    let auth = Auth::new(db, source, config)?;
    state.set_passwords(Arc::new(auth.clone()));
    Ok((state, auth))
}
