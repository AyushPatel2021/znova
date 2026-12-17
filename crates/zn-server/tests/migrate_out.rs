//! Migrations run outside server startup (docs/decisions.md section 5): a server without the owner's
//! URL waits not ready (`ZN-H495`) on a schema older than it needs, never migrating, and serves once
//! `zn migrate` ran; the start check is one statement on the control connection; a start with
//! `ZN_MIGRATE_ON_START=on` migrates and then holds no owner connection, and is refused beside
//! another instance (`ZN-H496`).

mod common;

use std::collections::HashMap;
use std::time::Duration;

use common::{Result, app_role, control_role, control_url};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use zn_server::config::Config;
use zn_server::migrate;
use zn_sql::admin::Admin;
use zn_sql::control::{Control, SERVER_APPLICATION};
use zn_testkit::{Budget, TestDb};

/// An empty module path, removed whatever the test's outcome.
struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn scratch() -> Result<Scratch> {
    let path = std::env::temp_dir().join(format!(
        "zn-server-migrate-out-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path)?;
    Ok(Scratch(path))
}

fn free_port() -> Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

/// The settings of a server on `port` over `db` with an empty module path; `extra` added or, when
/// empty, removed.
fn config(db: &TestDb, path: &Scratch, port: u16, extra: &[(&str, &str)]) -> Result<Config> {
    let mut vars: HashMap<&str, String> = [
        ("ZN_DATABASE_URL", db.app_url().to_owned()),
        ("ZN_CONTROL_DATABASE_URL", control_url(db)?),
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
            vars.insert(k, (*v).to_owned());
        }
    }
    Ok(Config::from_vars(|k| vars.get(k).cloned())?)
}

/// `GET path` over a fresh connection to `port`: the status and the body.
async fn get(egress: &zn_egress::Egress, port: u16, path: &str) -> Result<(u16, String)> {
    let op = zn_egress::Destination::Operator(zn_egress::Operator::new(&format!(
        "http://127.0.0.1:{port}"
    ))?);
    let mut stream = egress
        .connect_checked(&op, "127.0.0.1", port, Duration::from_secs(2))
        .await?
        .into_stream();
    let request = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await?;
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
async fn until(egress: &zn_egress::Egress, port: u16, path: &str, want: u16) -> Result<String> {
    let mut last = None;
    for _ in 0..600 {
        match get(egress, port, path).await {
            Ok((status, body)) if status == want => return Ok(body),
            Ok(other) => last = Some(other),
            Err(_) => {}
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(format!("{path} never answered {want}; last {last:?}").into())
}

/// Fails unless `check` holds, read as the owner: a `DO` block that raises otherwise (bounded
/// attempts, for a backend that is still closing).
async fn holds(db: &TestDb, what: &str, check: &str) -> Result {
    let admin = Admin::connect(db.owner_url()).await?;
    let script = format!("DO $$ BEGIN IF NOT ({check}) THEN RAISE EXCEPTION 'no'; END IF; END $$");
    for _ in 0..100 {
        if admin.script(&script).await.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(format!("{what}: {check}").into())
}

/// A test database whose later tables stay out of the application role's reach, as in a deployment
/// (the test kit grants it every new table by default; the start refuses that, `ZN-H434`).
async fn database() -> Result<TestDb> {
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

/// Every framework migration and an empty module install for every tenant: what `zn migrate` runs.
async fn zn_migrate(db: &TestDb, config: &Config) -> Result {
    migrate::run(db.owner_url(), &migrate::lists(config)?).await?;
    let tenants = Control::connect(&config.control_database_url)
        .await?
        .tenant_ids()
        .await?;
    zn_install::Executor::new(db.owner_url(), config.app_role.clone(), db.db().clone())
        .run(&[], &tenants, &config.install_options())
        .await?;
    Ok(())
}

#[test]
fn a_server_without_the_owner_url_waits_for_zn_migrate_and_then_serves() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let path = scratch()?;
        let port = free_port()?;
        let config = config(&db, &path, port, &[])?;
        assert!(config.admin_database_url.is_none() && !config.migrate_on_start);
        // Everything but the control role's reads: the start cannot read the version yet.
        let lists = migrate::lists(&config)?;
        migrate::run(db.owner_url(), &lists[..lists.len() - 1]).await?;
        let egress = zn_egress::Egress::new()?;
        let migrating = config.clone();
        let client = async {
            let waiting = until(&egress, port, "/health/ready", 503).await?;
            assert!(waiting.contains("\"code\":\"ZN-H495\""), "{waiting}");
            assert!(waiting.contains("run zn migrate"), "{waiting}");
            assert!(
                !waiting.contains("server-0002"),
                "names no migration: {waiting}"
            );
            assert_eq!(get(&egress, port, "/health/live").await?.0, 200);
            let api = get(&egress, port, "/api/v1/models/x/search").await?;
            assert_eq!(api.0, 503, "{api:?}");
            // The framework only: still behind (no module release), still waiting.
            migrate::run(db.owner_url(), &lists).await?;
            let still = until(&egress, port, "/health/ready", 503).await?;
            assert!(still.contains("ZN-H495"), "{still}");
            // It never migrated: no schema release was recorded by it.
            holds(
                &db,
                "no release",
                "NOT EXISTS (SELECT 1 FROM zn_schema_release)",
            )
            .await?;
            zn_migrate(&db, &migrating).await?;
            until(&egress, port, "/health/ready", 200).await?;
            // Served, not one owner connection: the server never had the URL.
            holds(
                &db,
                "no other owner session",
                "NOT EXISTS (SELECT 1 FROM pg_stat_activity WHERE datname = current_database() \
                 AND usename = current_user AND pid <> pg_backend_pid())",
            )
            .await?;
            holds(
                &db,
                "the server's connections are named",
                &format!(
                    "EXISTS (SELECT 1 FROM pg_stat_activity WHERE datname = current_database() \
                     AND application_name = '{SERVER_APPLICATION}')"
                ),
            )
            .await?;
            Ok::<(), Box<dyn std::error::Error>>(())
        };
        tokio::select! {
            served = Box::pin(zn_server::serve(config)) => {
                Err(format!("the server stopped: {served:?}").into())
            }
            done = client => done,
        }
    })?
}

#[test]
fn a_server_on_a_migrated_database_serves_at_once_after_one_statement() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let path = scratch()?;
        let port = free_port()?;
        let config = config(&db, &path, port, &[])?;
        zn_migrate(&db, &config).await?;
        // Rule 17: the start's check is one statement on the control connection.
        let control = Control::connect(&config.control_database_url).await?;
        let ids = migrate::ids(&migrate::lists(&config)?);
        let (checked, sent) =
            zn_testkit::measure(zn_server::schema::check(&control, &ids, &[])).await;
        assert!(
            matches!(checked, zn_server::schema::Check::Ready(_)),
            "{checked:?}"
        );
        Budget {
            statements: 1,
            round_trips: 1,
        }
        .check("the start's schema check", sent)?;
        let egress = zn_egress::Egress::new()?;
        let client = async {
            until(&egress, port, "/health/ready", 200).await?;
            Ok::<(), Box<dyn std::error::Error>>(())
        };
        tokio::select! {
            served = Box::pin(zn_server::serve(config)) => {
                Err(format!("the server stopped: {served:?}").into())
            }
            done = client => done,
        }
    })?
}

#[test]
fn a_start_that_migrates_then_holds_no_owner_connection() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let path = scratch()?;
        let port = free_port()?;
        // The owner's connections are told apart by their name.
        let owner = format!("{} application_name=zn_owner_canary", db.owner_url());
        let config = config(
            &db,
            &path,
            port,
            &[
                ("ZN_MIGRATE_ON_START", "on"),
                ("ZN_ADMIN_DATABASE_URL", &owner),
            ],
        )?;
        assert!(
            !format!("{config:?}").contains("zn_owner_canary"),
            "{config:?}"
        );
        let egress = zn_egress::Egress::new()?;
        let client = async {
            until(&egress, port, "/health/ready", 200).await?;
            holds(&db, "migrated", "EXISTS (SELECT 1 FROM zn_schema_release)").await?;
            holds(
                &db,
                "no owner connection after the start",
                "NOT EXISTS (SELECT 1 FROM pg_stat_activity WHERE datname = current_database() \
                 AND application_name = 'zn_owner_canary')",
            )
            .await?;
            Ok::<(), Box<dyn std::error::Error>>(())
        };
        tokio::select! {
            served = Box::pin(zn_server::serve(config)) => {
                Err(format!("the server stopped: {served:?}").into())
            }
            done = client => done,
        }
    })?
}

#[test]
fn a_start_that_migrates_is_refused_beside_another_instance() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let path = scratch()?;
        let config = config(
            &db,
            &path,
            free_port()?,
            &[
                ("ZN_MIGRATE_ON_START", "on"),
                ("ZN_ADMIN_DATABASE_URL", db.owner_url()),
            ],
        )?;
        // Another instance: a pool named like a server's (the test database's own pool, named
        // `znova`, does not count).
        let other = zn_sql::Db::connect(&zn_sql::DbConfig {
            application_name: Some(SERVER_APPLICATION),
            ..zn_sql::DbConfig::new(db.app_url())
        })
        .await?;
        let refused = zn_server::serve(config).await;
        let Err(zn_server::StartError::Migrate(e)) = &refused else {
            return Err(format!("not refused: {refused:?}").into());
        };
        assert_eq!(e.code(), "ZN-H496");
        assert!(e.to_string().starts_with("ZN-H496: "), "{e}");
        // Refused before any DDL: not even the ledger exists.
        holds(
            &db,
            "nothing migrated",
            "to_regclass('zn_migration') IS NULL",
        )
        .await?;
        drop(other);
        Ok(())
    })?
}
