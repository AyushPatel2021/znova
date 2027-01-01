//! A server started in a test process as `zn serve` starts one: its settings over a test database,
//! `zn migrate`'s work, and requests to its port through zn-egress.

use std::collections::HashMap;
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use zn_server::config::Config;
use zn_server::migrate;
use zn_sql::admin::Admin;
use zn_sql::control::Control;
use zn_testkit::TestDb;

use super::{Result, app_role, control_role, control_url};

/// An empty module path, removed whatever the test's outcome.
pub struct Scratch(pub std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn scratch() -> Result<Scratch> {
    let path = std::env::temp_dir().join(format!(
        "zn-server-serve-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path)?;
    Ok(Scratch(path))
}

pub fn free_port() -> Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

/// The settings of a server on `port` over `db` with an empty module path; `extra` added or, when
/// empty, removed.
pub fn config(db: &TestDb, path: &Scratch, port: u16, extra: &[(&str, &str)]) -> Result<Config> {
    let vars = vars(db, path, port, extra)?;
    Ok(Config::from_vars(|k| vars.get(k).cloned())?)
}

/// The variables [`config`] reads, for a server in a process of its own.
pub fn vars<'a>(
    db: &TestDb,
    path: &Scratch,
    port: u16,
    extra: &[(&'a str, &str)],
) -> Result<HashMap<&'a str, String>> {
    let mut vars: HashMap<&str, String> = [
        ("ZN_DATABASE_URL", db.app_url().to_owned()),
        ("ZN_CONTROL_DATABASE_URL", control_url(db)?),
        // No breached list in tests, on purpose (decisions 7.9 "Where it ships").
        ("ZN_BREACHED_FILE", "off".to_owned()),
        ("ZN_MODULE_PATH", path.0.display().to_string()),
        ("ZN_APP_ROLE", app_role()?.ident().as_str().to_owned()),
        (
            "ZN_CONTROL_ROLE",
            control_role()?.ident().as_str().to_owned(),
        ),
        (
            "ZN_ACROSS_ROLE",
            std::env::var("ZN_TEST_PG_ACROSS").unwrap_or_else(|_| "zn_across".to_owned()),
        ),
        ("ZN_LISTEN", format!("127.0.0.1:{port}")),
        ("ZN_JOBS", "off".to_owned()),
        ("ZN_SCHEMA_CHECK_MAX_MS", "1000".to_owned()),
    ]
    .into_iter()
    .collect();
    for (k, v) in extra {
        if v.is_empty() {
            vars.remove(k);
        } else {
            vars.insert(*k, (*v).to_owned());
        }
    }
    Ok(vars)
}

/// `GET path` over a fresh connection to `port`: the status and the body.
pub async fn get(port: u16, path: &str) -> Result<(u16, String)> {
    send(
        port,
        &format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"),
    )
    .await
}

/// A connection to `port` through a fresh zn-egress client: refused connects while a start migrates
/// would open one client's circuit breaker for its cooldown, longer than [`until`] polls.
pub async fn connect(port: u16) -> Result<tokio::net::TcpStream> {
    let egress = zn_egress::Egress::new()?;
    let op = zn_egress::Destination::Operator(zn_egress::Operator::new(&format!(
        "http://127.0.0.1:{port}"
    ))?);
    Ok(egress
        .connect_checked(&op, "127.0.0.1", port, Duration::from_secs(2))
        .await?
        .into_stream())
}

/// `request` over a fresh connection to `port` ([`connect`]). The status and the body.
pub async fn send(port: u16, request: &str) -> Result<(u16, String)> {
    let mut stream = connect(port).await?;
    stream.write_all(request.as_bytes()).await?;
    answer(&mut stream).await
}

/// The answer on `stream`, read to its end. The status and the body.
pub async fn answer(stream: &mut tokio::net::TcpStream) -> Result<(u16, String)> {
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await?;
    let text = String::from_utf8_lossy(&answer).into_owned();
    let status = text
        .strip_prefix("HTTP/1.1 ")
        .and_then(|rest| rest.get(..3))
        .ok_or_else(|| format!("not an HTTP answer: {text:?}"))?
        .parse()?;
    let body = text.split("\r\n\r\n").nth(1).unwrap_or_default().to_owned();
    Ok((status, body))
}

/// Polls `GET path` (bounded attempts, no timing claim) until it answers `want`; the body.
pub async fn until(port: u16, path: &str, want: u16) -> Result<String> {
    let mut last = None;
    for _ in 0..600 {
        match get(port, path).await {
            Ok((status, body)) if status == want => return Ok(body),
            Ok(other) => last = Some(other),
            Err(_) => {}
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(format!("{path} never answered {want}; last {last:?}").into())
}

/// A test database whose later tables stay out of the application role's reach, as in a deployment
/// (the test kit grants it every new table by default; the start refuses that, `ZN-H434`).
pub async fn database() -> Result<TestDb> {
    let db = TestDb::new("server", "SELECT 1").await?;
    let app = app_role()?;
    let app = app.ident().as_str();
    Admin::connect(db.owner_url())
        .await?
        .script(&format!(
            "ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON TABLES FROM \"{app}\";\
             ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON SEQUENCES FROM \"{app}\""
        ))
        .await?;
    Ok(db)
}

/// What `zn migrate` runs: every framework migration, then the module path installed for every
/// tenant. The framework migrations it applied, and whether it recorded a schema release.
pub async fn zn_migrate(db: &TestDb, config: &Config) -> Result<(Vec<&'static str>, bool)> {
    let applied = migrate::run(db.owner_url(), &migrate::lists(config)?).await?;
    let released = install(db, config).await?;
    Ok((applied, released))
}

/// The module path installed for every tenant as the owner; whether a schema release was recorded.
pub async fn install(db: &TestDb, config: &Config) -> Result<bool> {
    let tenants = Control::connect(&config.control_database_url)
        .await?
        .tenant_ids()
        .await?;
    let modules = zn_install::load_path(&config.module_path)?;
    let outcome =
        zn_install::Executor::new(db.owner_url(), config.app_role.clone(), db.db().clone())
            .run(&modules, &tenants, &config.install_options())
            .await?;
    Ok(outcome.release.is_some())
}
