//! Migrations run outside server startup (docs/decisions.md section 5): a server without the owner's
//! URL waits not ready (`ZN-H495`) on a schema older than it needs, or while a migration run holds
//! the lock, never migrating, and serves once `zn migrate` ran; the start check is one statement on
//! the control connection; an owner URL without `ZN_MIGRATE_ON_START=on` refuses the start
//! (`ZN-H503`); a start with `on` migrates and then holds no owner connection, and is refused beside
//! another instance (`ZN-H496`), also when two start together; an upgrade from the previous release
//! applies only the control role's reads, once.

mod common;

use common::serve::{
    Scratch, config, database, free_port, get, install, scratch, send, until, zn_migrate,
};

use std::time::Duration;

use common::{Result, control_role};
use serde_json::Value as Json;
use zn_server::migrate;
use zn_sql::admin::Admin;
use zn_sql::control::{Control, MIGRATION_LOCK, SERVER_APPLICATION};
use zn_testkit::{Budget, TestDb};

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
            assert!(waiting.contains("the server's log says"), "{waiting}");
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

// ── an older binary on a newer database | #986 ──

/// Records a framework migration no list of this binary has, as a newer `zn` would.
async fn by_newer(db: &TestDb) -> Result {
    Ok(Admin::connect(db.owner_url())
        .await?
        .script("INSERT INTO zn_migration (id) VALUES ('later-0001-x')")
        .await?)
}

/// In both modes a start on a newer database serves the installed modules and records nothing. The
/// start that migrates comes first: it is refused beside another server's connections (`ZN-H496`), and
/// a server dropped here leaves its own open.
#[test]
fn a_start_on_a_newer_database_serves_the_installed_modules() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let path = module_path()?;
        zn_migrate(&db, &config(&db, &path, free_port()?, &[])?).await?;
        by_newer(&db).await?;
        let on = [
            ("ZN_MIGRATE_ON_START", "on"),
            ("ZN_ADMIN_DATABASE_URL", db.owner_url()),
        ];
        for extra in [&on[..], &[][..]] {
            let port = free_port()?;
            let config = config(&db, &path, port, extra)?;
            tokio::select! {
                served = Box::pin(zn_server::serve(config)) => {
                    return Err(format!("the server stopped: {served:?}").into());
                }
                done = until(port, "/health/ready", 200) => done?,
            };
            holds(
                &db,
                "one release",
                "(SELECT count(*) FROM zn_schema_release) = 1",
            )
            .await?;
        }
        Ok(())
    })?
}

/// Modules the newer database does not serve: a start that migrates is refused with `ZN-M114`, one
/// that does not waits, and its answer names neither the code nor the unknown migration.
#[test]
fn a_start_on_a_newer_database_with_other_modules_waits_or_is_refused() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let empty = scratch()?;
        let path = module_path()?;
        zn_migrate(&db, &config(&db, &empty, free_port()?, &[])?).await?;
        by_newer(&db).await?;
        let on = [
            ("ZN_MIGRATE_ON_START", "on"),
            ("ZN_ADMIN_DATABASE_URL", db.owner_url()),
        ];
        let refused = Box::pin(zn_server::serve(config(&db, &path, free_port()?, &on)?)).await;
        let text = refused
            .err()
            .ok_or("a start that migrates served")?
            .to_string();
        assert!(text.contains("ZN-M114: "), "{text}");
        assert!(text.contains("later-0001-x"), "{text}");
        holds(
            &db,
            "nothing planned",
            "(SELECT count(*) FROM zn_schema_release) = 1 AND to_regclass('demo_item') IS NULL",
        )
        .await?;

        let port = free_port()?;
        let config = config(&db, &path, port, &[])?;
        let client = async {
            let waiting = until(port, "/health/ready", 503).await?;
            assert!(waiting.contains("\"code\":\"ZN-H495\""), "{waiting}");
            for named in ["ZN-M114", "later-0001", "zn migrate"] {
                assert!(!waiting.contains(named), "{waiting}");
            }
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

/// A start of this release before `install-0016-held` ran: the release table lacks a column the
/// version statement names. That is behind (`ZN-H495`), not unreadable, and ends with the
/// migration (docs/decisions.md section 5 "The columns of a release row").
#[test]
fn a_start_before_the_release_tables_newest_columns_is_behind() -> Result {
    use zn_server::schema::{Check, check};
    zn_sql::block_on(async {
        let db = database().await?;
        let path = scratch()?;
        let config = config(&db, &path, free_port()?, &[])?;
        zn_migrate(&db, &config).await?;
        let owner = Admin::connect(db.owner_url()).await?;
        owner
            .script(
                "ALTER TABLE zn_schema_release DROP COLUMN held, DROP COLUMN loose; \
                 DELETE FROM zn_migration WHERE id = 'install-0016-held'",
            )
            .await?;
        let control = Control::connect(&config.control_database_url).await?;
        let ids = migrate::ids(&migrate::lists(&config)?);
        let checked = check(&control, &ids, &[]).await;
        assert!(
            matches!(&checked, Check::Behind(why) if why.contains("pending framework migration")),
            "{checked:?}"
        );
        zn_migrate(&db, &config).await?;
        let checked = check(&control, &ids, &[]).await;
        assert!(matches!(checked, Check::Ready(_)), "{checked:?}");
        Ok(())
    })?
}
