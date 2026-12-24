//! Migrations run outside server startup (docs/decisions.md section 5): a server without the owner's
//! URL waits not ready (`ZN-H495`) on a schema older than it needs, or while a migration run holds
//! the lock, never migrating, and serves once `zn migrate` ran; the start check is one statement on
//! the control connection; an owner URL without `ZN_MIGRATE_ON_START=on` refuses the start
//! (`ZN-H503`); a start with `on` migrates and then holds no owner connection, and is refused beside
//! another instance (`ZN-H496`), also when two start together; an upgrade from the previous release
//! applies only the control role's reads, once.

mod common;

use std::collections::HashMap;
use std::time::Duration;

use common::{Result, app_role, control_role, control_url};
use serde_json::Value as Json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use zn_server::config::Config;
use zn_server::migrate;
use zn_sql::admin::Admin;
use zn_sql::control::{Control, MIGRATION_LOCK, SERVER_APPLICATION};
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
            vars.insert(k, (*v).to_owned());
        }
    }
    Ok(Config::from_vars(|k| vars.get(k).cloned())?)
}

/// `GET path` over a fresh connection to `port`: the status and the body.
async fn get(port: u16, path: &str) -> Result<(u16, String)> {
    send(
        port,
        &format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"),
    )
    .await
}

/// `request` over a fresh connection to `port`, through a fresh zn-egress client: refused connects
/// while a start migrates would open one client's circuit breaker for its cooldown, longer than
/// [`until`] polls. The status and the body.
async fn send(port: u16, request: &str) -> Result<(u16, String)> {
    let egress = zn_egress::Egress::new()?;
    let op = zn_egress::Destination::Operator(zn_egress::Operator::new(&format!(
        "http://127.0.0.1:{port}"
    ))?);
    let mut stream = egress
        .connect_checked(&op, "127.0.0.1", port, Duration::from_secs(2))
        .await?
        .into_stream();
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
async fn until(port: u16, path: &str, want: u16) -> Result<String> {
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

/// What `zn migrate` runs: every framework migration, then the module path installed for every
/// tenant. The framework migrations it applied, and whether it recorded a schema release.
async fn zn_migrate(db: &TestDb, config: &Config) -> Result<(Vec<&'static str>, bool)> {
    let applied = migrate::run(db.owner_url(), &migrate::lists(config)?).await?;
    let released = install(db, config).await?;
    Ok((applied, released))
}

/// The module path installed for every tenant as the owner; whether a schema release was recorded.
async fn install(db: &TestDb, config: &Config) -> Result<bool> {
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

const BUNDLE: &str = "export function score(b) { return { cols: { score: [] } }; }\n\
                      export function total(b) { return { cols: { total: [] } }; }\n";

/// The demo fixture as a built module in a scratch module path (as `tests/install.rs`).
fn module_path() -> Result<Scratch> {
    let mut manifests: Vec<Json> = serde_json::from_str(common::FIXTURE)?;
    let mut demo = manifests.remove(0);
    demo["logic"]["sha256"] = Json::String(zn_install::bundle::sha256_hex(BUNDLE.as_bytes()));
    let root = scratch()?;
    let dir = root.0.join("demo");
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
    Ok(root)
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
        let without_reads: Vec<Vec<_>> = lists
            .iter()
            .map(|list| {
                list.iter()
                    .filter(|m| m.id != "server-0002-control-reads")
                    .cloned()
                    .collect()
            })
            .collect();
        migrate::run(db.owner_url(), &without_reads).await?;
        let migrating = config.clone();
        let client = async {
            let waiting = until(port, "/health/ready", 503).await?;
            assert!(waiting.contains("\"code\":\"ZN-H495\""), "{waiting}");
            assert!(waiting.contains("run zn migrate"), "{waiting}");
            assert!(
                !waiting.contains("server-0002"),
                "names no migration: {waiting}"
            );
            assert_eq!(get(port, "/health/live").await?.0, 200);
            let api = get(port, "/api/v1/models/x/search").await?;
            assert_eq!(api.0, 503, "{api:?}");
            // The framework only: still behind (no module release), still waiting.
            migrate::run(db.owner_url(), &lists).await?;
            let still = until(port, "/health/ready", 503).await?;
            assert!(still.contains("ZN-H495"), "{still}");
            // It never migrated: no schema release was recorded by it.
            holds(
                &db,
                "no release",
                "NOT EXISTS (SELECT 1 FROM zn_schema_release)",
            )
            .await?;
            zn_migrate(&db, &migrating).await?;
            until(port, "/health/ready", 200).await?;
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
        let client = async {
            until(port, "/health/ready", 200).await?;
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
        let client = async {
            until(port, "/health/ready", 200).await?;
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

#[test]
fn a_run_holding_the_lock_keeps_its_target_unserved_until_it_ends() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let path = scratch()?;
        let port = free_port()?;
        let config = config(&db, &path, port, &[])?;
        zn_migrate(&db, &config).await?;
        // A run in progress: its release is recorded, its data half may still be moving tenants.
        let runner = Admin::connect(db.owner_url()).await?;
        runner
            .script(&format!("SELECT pg_advisory_lock({MIGRATION_LOCK})"))
            .await?;
        let control = Control::connect(&config.control_database_url).await?;
        let ids = migrate::ids(&migrate::lists(&config)?);
        let (checked, sent) =
            zn_testkit::measure(zn_server::schema::check(&control, &ids, &[])).await;
        assert!(
            matches!(&checked, zn_server::schema::Check::Behind(why) if why.contains("lock")),
            "{checked:?}"
        );
        Budget {
            statements: 1,
            round_trips: 1,
        }
        .check("the start's schema check while a run holds the lock", sent)?;
        let client = async {
            let waiting = until(port, "/health/ready", 503).await?;
            assert!(waiting.contains("\"code\":\"ZN-H495\""), "{waiting}");
            runner
                .script(&format!("SELECT pg_advisory_unlock({MIGRATION_LOCK})"))
                .await?;
            until(port, "/health/ready", 200).await?;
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
fn an_owner_url_without_on_refuses_the_start() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let path = scratch()?;
        let canary = format!("{} application_name=zn_owner_canary", db.owner_url());
        let config = config(
            &db,
            &path,
            free_port()?,
            &[("ZN_ADMIN_DATABASE_URL", &canary)],
        )?;
        assert!(!config.migrate_on_start);
        let refused = zn_server::serve(config).await;
        let Err(e) = &refused else {
            return Err(format!("not refused: {refused:?}").into());
        };
        let text = e.to_string();
        assert!(
            text.starts_with("ZN-H430: ZN_ADMIN_DATABASE_URL: ZN-H503: "),
            "{text}"
        );
        assert!(
            !text.contains("zn_owner_canary") && !format!("{e:?}").contains("zn_owner_canary"),
            "{e:?}"
        );
        // Refused before any work: nothing was created.
        holds(
            &db,
            "nothing migrated",
            "to_regclass('zn_migration') IS NULL",
        )
        .await?;
        Ok(())
    })?
}

#[test]
fn of_two_starts_that_migrate_together_one_is_refused() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let path = scratch()?;
        let ports = [free_port()?, free_port()?];
        let on = [
            ("ZN_MIGRATE_ON_START", "on"),
            ("ZN_ADMIN_DATABASE_URL", db.owner_url()),
        ];
        let mut first = Box::pin(zn_server::serve(config(&db, &path, ports[0], &on)?));
        let mut second = Box::pin(zn_server::serve(config(&db, &path, ports[1], &on)?));
        let (stopped, refused) = tokio::select! {
            r = &mut first => (0, r),
            r = &mut second => (1, r),
        };
        let Err(zn_server::StartError::Migrate(e)) = &refused else {
            return Err(format!("start {stopped} stopped but was not refused: {refused:?}").into());
        };
        assert_eq!(e.code(), "ZN-H496", "{e}");
        let (serving, port) = if stopped == 0 {
            (second, ports[1])
        } else {
            (first, ports[0])
        };
        tokio::select! {
            served = serving => Err(format!("the other start stopped: {served:?}").into()),
            done = until(port, "/health/ready", 200) => done.map(|_| ()),
        }
    })?
}

#[test]
fn an_upgrade_from_the_previous_release_applies_only_the_control_reads_once() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let path = module_path()?;
        let port = free_port()?;
        let config = config(&db, &path, port, &[])?;
        // The previous release: every framework migration but the control role's reads, a module
        // installed and a tenant holding its install record.
        let lists = migrate::lists(&config)?;
        let previous: Vec<Vec<_>> = lists
            .iter()
            .map(|list| {
                list.iter()
                    .filter(|m| m.id != "server-0002-control-reads")
                    .cloned()
                    .collect()
            })
            .collect();
        migrate::run(db.owner_url(), &previous).await?;
        let acme = Control::connect(&config.control_database_url)
            .await?
            .create_tenant_with_host("Acme", "acme.test")
            .await?;
        assert!(install(&db, &config).await?, "the previous release");
        // The upgrade: exactly the new framework migration, the same modules (no new release).
        let (applied, released) = zn_migrate(&db, &config).await?;
        assert_eq!(applied, ["server-0002-control-reads"]);
        assert!(!released, "the same modules: no schema release");
        // Again: nothing.
        assert_eq!(zn_migrate(&db, &config).await?, (vec![], false));
        let role = control_role()?;
        let role = role.ident().as_str();
        for table in [
            "zn_migration",
            "zn_schema_release",
            "zn_flag",
            "zn_tenant_sync",
        ] {
            holds(
                &db,
                &format!("the control role reads {table} only"),
                &format!(
                    "has_table_privilege('{role}', '{table}', 'SELECT') \
                     AND NOT has_table_privilege('{role}', '{table}', 'INSERT') \
                     AND NOT has_table_privilege('{role}', '{table}', 'UPDATE') \
                     AND NOT has_table_privilege('{role}', '{table}', 'DELETE')"
                ),
            )
            .await?;
        }
        let client = async {
            until(port, "/health/ready", 200).await?;
            // The tenant's host resolves (to the auth layer's answer, nobody being signed in), an
            // unknown one does not.
            let search = |host: &str| {
                format!(
                    "POST /api/v1/models/demo:item/search HTTP/1.1\r\nHost: {host}\r\n\
                     Content-Type: application/json\r\nContent-Length: 2\r\n\
                     Connection: close\r\n\r\n{{}}"
                )
            };
            assert_eq!(send(port, &search("acme.test")).await?.0, 401);
            assert_eq!(send(port, &search("nobody.test")).await?.0, 404);
            Ok::<(), Box<dyn std::error::Error>>(())
        };
        tokio::select! {
            served = Box::pin(zn_server::serve(config)) => {
                return Err(format!("the server stopped: {served:?}").into());
            }
            done = client => done?,
        }
        // The tenant's install record reads back.
        let tx = db.db().begin(acme).await?;
        let installed = zn_install::record::installed(&tx).await?;
        tx.rollback().await?;
        assert_eq!(installed.keys().collect::<Vec<_>>(), ["demo"]);
        Ok(())
    })?
}

// ── The control role judged again after the wait | R-rights2 ──

/// A start on an empty database checks the control role before any table exists, so nothing can
/// refuse it then; once `zn migrate` made the tables, an operator's grant of `TRIGGER` on the key
/// check to the control role (`ZN-H523`) must still refuse the start instead of serving: the
/// control role is judged again when the schema fits.
#[test]
fn a_waiting_start_judges_the_control_role_again_once_the_schema_fits() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let path = scratch()?;
        let port = free_port()?;
        let config = config(&db, &path, port, &[])?;
        let migrating = config.clone();
        let role = control_role()?;
        let client = async {
            let waiting = until(port, "/health/ready", 503).await?;
            assert!(waiting.contains("\"code\":\"ZN-H495\""), "{waiting}");
            migrate::run(db.owner_url(), &migrate::lists(&migrating)?).await?;
            Admin::connect(db.owner_url())
                .await?
                .script(&format!(
                    "GRANT TRIGGER ON {} TO \"{}\"",
                    zn_sql::secret::CHECK_TABLE,
                    role.ident().as_str()
                ))
                .await?;
            install(&db, &migrating).await?;
            // The schema fits now: a start that judged the role only before would serve.
            until(port, "/health/ready", 200).await?;
            Ok::<(), Box<dyn std::error::Error>>(())
        };
        tokio::select! {
            served = Box::pin(zn_server::serve(config)) => {
                let e = served.err().map(|e| e.to_string());
                assert!(
                    e.as_deref().is_some_and(|m| m.starts_with("ZN-H523: ZN_CONTROL_ROLE")
                        && m.contains(&format!("holds TRIGGER on {}:", zn_sql::secret::CHECK_TABLE))),
                    "{e:?}"
                );
                Ok(())
            }
            done = client => Err(format!("served with the trigger right: {done:?}").into()),
        }
    })?
}

// ── The job payload limit is applied at start (#472) ──

/// `ZN_JOBS_PAYLOAD_BYTES` holds for every enqueue of the serving process, a worker or not: after a
/// start at 2 KiB a payload of one byte more is refused. The other tests of this binary enqueue
/// nothing near it.
#[test]
fn a_start_applies_the_job_payload_limit() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let path = scratch()?;
        let port = free_port()?;
        let config = config(&db, &path, port, &[("ZN_JOBS_PAYLOAD_BYTES", "2048")])?;
        zn_migrate(&db, &config).await?;
        let client = async {
            until(port, "/health/ready", 200).await?;
            // Refused before any statement, so any tenant's transaction serves.
            let tx = db.db().begin(zn_sql::query::TenantId(1)).await?;
            let job = zn_jobs::NewJob::new(
                "sales:expire",
                serde_json::json!("x".repeat(2047)),
                zn_jobs::RunAs::Role("sales:manager".into()),
            );
            let refused = zn_jobs::enqueue(&tx, &job).await.map_err(|e| e.code());
            tx.rollback().await?;
            assert_eq!(refused, Err("ZN-J712"));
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
