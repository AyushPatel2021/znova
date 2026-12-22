//! Startup installs modules only through the install executor: the module on `ZN_MODULE_PATH` is
//! installed for every tenant and the registry is built from what is installed; a dev build is served
//! only on a database flagged `dev` (`ZN-H436`), and an unbuilt module stops the start. A tenant whose
//! shipped data fails is held: its requests are refused (`ZN-H426`) while the other tenants serve.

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

/// Numbers the scratch module paths: the tests of this file run in parallel.
static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The demo fixture as a built module in a scratch module path, with a real bundle and a lockfile.
fn module_path(disabled: &[&str]) -> Result<ModulePath> {
    let mut manifests: Vec<Json> = serde_json::from_str(common::FIXTURE)?;
    let mut demo = manifests.remove(0);
    demo["logic"]["sha256"] = Json::String(zn_install::bundle::sha256_hex(BUNDLE.as_bytes()));
    demo["module"]["disabled"] = serde_json::json!(disabled);
    let root = std::env::temp_dir().join(format!(
        "zn-server-install-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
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

/// The owner URL of `config`, which a start with `ZN_MIGRATE_ON_START=on` takes out of it.
fn owner(config: &Config) -> Result<zn_server::config::OwnerUrl> {
    Ok(config
        .admin_database_url
        .clone()
        .ok_or("ZN_ADMIN_DATABASE_URL is set in these tests")?)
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
            // The executor writes each tenant's schedule states into the queue's tables, and lists
            // the held tenants through `zn_held_tenants`.
            zn_jobs::framework_migrations(&config.app_role)?,
            zn_sql::across::framework_migrations(&config.app_role, &config.across_role)?,
            zn_sql::across::held_migrations(&config.app_role, &config.across_role)?,
            // The install run makes every tenant's audit head and the log's partitions.
            zn_sql::audit::framework_migrations(
                &config.app_role,
                &config.audit_role,
                zn_sql::partition::Month::now(),
            )?,
        ];
        zn_server::migrate::run(db.owner_url(), &lists).await?;
        let control = Control::connect(&config.control_database_url).await?;
        let acme = control.create_tenant("Acme").await?;
        let first =
            zn_server::startup::install(&config, &owner(&config)?, &control, db.db()).await?;
        assert!(first.registry.model("demo:item").is_some());
        assert!(first.release.is_some());
        assert_eq!(first.bundles.get("demo").map(String::as_str), Some(BUNDLE));
        let tx = db.db().begin(acme).await?;
        let installed = zn_install::record::installed(&tx).await?;
        tx.rollback().await?;
        assert_eq!(installed.keys().collect::<Vec<_>>(), ["demo"]);
        // Started again with nothing changed, it plans nothing.
        let again =
            zn_server::startup::install(&config, &owner(&config)?, &control, db.db()).await?;
        assert_eq!(again.release, None);
        assert_eq!(again.registry.models().len(), first.registry.models().len());

        let unbuilt = path.0.join("other");
        std::fs::create_dir_all(&unbuilt)?;
        std::fs::write(unbuilt.join("module.ts"), "")?;
        let refused = zn_server::startup::install(&config, &owner(&config)?, &control, db.db())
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
            // The executor writes each tenant's schedule states into the queue's tables, and lists
            // the held tenants through `zn_held_tenants`.
            zn_jobs::framework_migrations(&config.app_role)?,
            zn_sql::across::framework_migrations(&config.app_role, &config.across_role)?,
            zn_sql::across::held_migrations(&config.app_role, &config.across_role)?,
            // The install run makes every tenant's audit head and the log's partitions.
            zn_sql::audit::framework_migrations(
                &config.app_role,
                &config.audit_role,
                zn_sql::partition::Month::now(),
            )?,
        ];
        zn_server::migrate::run(db.owner_url(), &lists).await?;
        let control = Control::connect(&config.control_database_url).await?;
        let refused = zn_server::startup::install(&config, &owner(&config)?, &control, db.db())
            .await
            .err();
        assert!(
            refused.is_some_and(|e| e.to_string().starts_with("ZN-M070")),
            "the executor refuses before anything is applied"
        );
        let executor =
            zn_install::Executor::new(db.owner_url(), config.app_role.clone(), db.db().clone());
        executor.mark_dev().await?;
        let installed =
            zn_server::startup::install(&config, &owner(&config)?, &control, db.db()).await?;
        assert!(installed.registry.has_disabled());
        Ok(())
    })?
}

/// `method path` on `host` (as a demo user, through the test principal layer): the status and the
/// error code, if any.
async fn answer(
    app: &axum::Router,
    method: axum::http::Method,
    host: &str,
    path: &str,
) -> Result<(axum::http::StatusCode, Option<String>)> {
    use tower::ServiceExt;
    let req = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header(axum::http::header::HOST, host)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .header("x-test-user", common::USER)
        .body(axum::body::Body::from(
            r#"{"login": "a@example.com", "password": "p"}"#,
        ))?;
    let response = app.clone().oneshot(req).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
    let body: Json = serde_json::from_slice(&bytes)?;
    Ok((status, body["code"].as_str().map(str::to_owned)))
}

/// Inserts a `demo:unit` with `code` for `tenant` by hand; returns its id.
async fn unit_by_hand(
    db: &TestDb,
    registry: &zn_engine::registry::Registry,
    tenant: zn_sql::query::TenantId,
    code: &str,
) -> Result<i64> {
    let table = registry.model("demo:unit").ok_or("no unit")?.table.clone();
    let tx = db.db().begin(tenant).await?;
    let rows = tx
        .insert(&zn_sql::query::Insert {
            tenant,
            alias: table.clone(),
            table,
            columns: vec![zn_sql::Ident::new("code")?],
            computed: Vec::new(),
            rows: vec![vec![Some(zn_sql::query::Value::Text(code.into()))]],
            returning: vec![zn_sql::Ident::new("id")?],
        })
        .await?;
    tx.commit().await?;
    match rows.first().and_then(|r| r.first()) {
        Some(Some(zn_sql::query::Value::Int(id))) => Ok(*id),
        _ => Err("no id returned".into()),
    }
}

/// Deletes `tenant`'s `demo:unit` `id`.
async fn delete_unit(
    db: &TestDb,
    registry: &zn_engine::registry::Registry,
    tenant: zn_sql::query::TenantId,
    id: i64,
) -> Result {
    let table = registry.model("demo:unit").ok_or("no unit")?.table.clone();
    let tx = db.db().begin(tenant).await?;
    tx.delete(&zn_sql::query::Delete {
        tenant,
        from: zn_sql::query::TableRef {
            table,
            alias: zn_sql::Ident::new("u")?,
        },
        ids: vec![id],
        filter: zn_sql::query::Cond::True,
    })
    .await?;
    tx.commit().await?;
    Ok(())
}

/// The router over `installed`, with the test principal layer, or with the real auth layer.
fn router(
    db: &TestDb,
    control: Control,
    installed: &zn_server::startup::Installed,
    signed: bool,
) -> Result<axum::Router> {
    let state = zn_server::state::AppState::new(
        db.db().clone(),
        control,
        installed.registry.clone(),
        std::time::Duration::from_secs(30),
        installed.holds.clone(),
    );
    let deadline = std::time::Duration::from_secs(10);
    Ok(if signed {
        let auth = zn_auth::Auth::new(
            db.db().clone(),
            common::DemoUsers,
            zn_auth::AuthConfig::default(),
        )?;
        zn_server::app(state, deadline, 64 * 1024, zn_server::with_auth(&auth))
    } else {
        zn_server::app(state, deadline, 64 * 1024, |r| {
            r.layer(axum::middleware::from_fn(common::test_principal))
        })
    })
}

#[test]
fn a_tenant_whose_shipped_data_fails_is_held_while_the_others_serve() -> Result {
    use axum::http::{Method, StatusCode};
    zn_sql::block_on(async {
        let db = TestDb::new("server", "SELECT 1").await?;
        let path = module_path(&[])?;
        let config = config(&db, &path.0)?;
        let lists = vec![
            zn_server::migrate::control(&config.control_role)?,
            zn_auth::framework_migrations(&config.app_role)?,
            zn_install::framework_migrations(&config.app_role)?,
            // The executor writes each tenant's schedule states into the queue's tables, and lists
            // the held tenants through `zn_held_tenants`.
            zn_jobs::framework_migrations(&config.app_role)?,
            zn_sql::across::framework_migrations(&config.app_role, &config.across_role)?,
            zn_sql::across::held_migrations(&config.app_role, &config.across_role)?,
            // The install run makes every tenant's audit head and the log's partitions.
            zn_sql::audit::framework_migrations(
                &config.app_role,
                &config.audit_role,
                zn_sql::partition::Month::now(),
            )?,
        ];
        zn_server::migrate::run(db.owner_url(), &lists).await?;
        let control = Control::connect(&config.control_database_url).await?;
        let acme = control.create_tenant("Acme").await?;
        let beta = control.create_tenant("Beta").await?;
        control.add_host(common::ACME, acme).await?;
        control.add_host(common::BETA, beta).await?;
        let first =
            zn_server::startup::install(&config, &owner(&config)?, &control, db.db()).await?;
        assert!(first.holds.is_empty());
        // Both tenants make a unit by hand; the next release ships one with the same unique code.
        let acme_kg = unit_by_hand(&db, &first.registry, acme, "KG").await?;
        let beta_kg = unit_by_hand(&db, &first.registry, beta, "KG").await?;
        let data = path.0.join("demo/data");
        std::fs::create_dir_all(&data)?;
        let units = serde_json::json!({"format": 1, "model": "demo:unit",
            "records": [{"key": "kg", "values": {"code": "KG"}}]});
        std::fs::write(data.join("unit.json"), units.to_string())?;
        let refused = zn_server::startup::install(&config, &owner(&config)?, &control, db.db())
            .await
            .err()
            .map(|e| e.to_string());
        assert!(
            refused
                .as_deref()
                .is_some_and(|e| e.starts_with("ZN-H439: every tenant (2) is held")),
            "nothing could be served: {refused:?}"
        );
        // Beta removes its own: only Acme stays held, and Beta gets the shipped unit.
        delete_unit(&db, &first.registry, beta, beta_kg).await?;
        let installed =
            zn_server::startup::install(&config, &owner(&config)?, &control, db.db()).await?;
        assert_eq!(installed.holds.len(), 1);
        assert_eq!(
            installed.holds.get(acme).map(|h| h.code.as_str()),
            Some("ZN-M090")
        );
        let kg =
            zn_install::shipped::record_id(db.db(), &installed.registry, beta, "demo:unit", "kg")
                .await?
                .ok_or("beta has no shipped unit")?;
        let record = format!("/api/v1/models/demo:unit/records/{kg}");
        let app = router(&db, control.clone(), &installed, false)?;
        let held = (StatusCode::SERVICE_UNAVAILABLE, Some("ZN-H426".to_owned()));
        assert_eq!(
            answer(&app, Method::GET, common::ACME, &record).await?,
            held
        );
        assert_eq!(
            answer(&app, Method::GET, common::BETA, &record).await?.0,
            StatusCode::OK
        );
        // Show more of one related list goes through the same admission (its body is no page
        // request, so the tenant that serves answers 400 for it).
        let more = "/api/v1/models/demo:item/records/1/related/notes";
        assert_eq!(
            answer(&app, Method::POST, common::ACME, more).await?,
            held,
            "no show more on a held tenant"
        );
        assert_eq!(
            answer(&app, Method::POST, common::BETA, more).await?,
            (StatusCode::BAD_REQUEST, Some("ZN-H402".to_owned()))
        );
        let signed = router(&db, control.clone(), &installed, true)?;
        let login = "/api/v1/auth/login";
        assert_eq!(
            answer(&signed, Method::POST, common::ACME, login).await?,
            held,
            "no sign-in on a held tenant"
        );
        assert_ne!(
            answer(&signed, Method::POST, common::BETA, login).await?,
            held
        );
        // Acme removes its own too: the next start releases it and it serves.
        delete_unit(&db, &first.registry, acme, acme_kg).await?;
        let fixed =
            zn_server::startup::install(&config, &owner(&config)?, &control, db.db()).await?;
        assert!(fixed.holds.is_empty());
        let kg = zn_install::shipped::record_id(db.db(), &fixed.registry, acme, "demo:unit", "kg")
            .await?
            .ok_or("acme has no shipped unit")?;
        let app = router(&db, control.clone(), &fixed, false)?;
        let record = format!("/api/v1/models/demo:unit/records/{kg}");
        assert_eq!(
            answer(&app, Method::GET, common::ACME, &record).await?.0,
            StatusCode::OK
        );
        Ok(())
    })?
}

/// Readiness answers for the process, never for one tenant: a held tenant is refused on its own
/// requests (`ZN-H426`), and a start with every tenant held is refused (`ZN-H439`, above), so the
/// probe neither counts tenants nor tells a caller how many are held.
#[test]
fn readiness_does_not_count_held_tenants() -> Result {
    use axum::http::{Method, StatusCode};
    zn_sql::block_on(async {
        let db = TestDb::new("server", "SELECT 1").await?;
        let path = module_path(&[])?;
        let config = config(&db, &path.0)?;
        let lists = vec![
            zn_server::migrate::control(&config.control_role)?,
            zn_install::framework_migrations(&config.app_role)?,
            // The executor writes each tenant's schedule states into the queue's tables, and lists
            // the held tenants through `zn_held_tenants`.
            zn_jobs::framework_migrations(&config.app_role)?,
            zn_sql::across::framework_migrations(&config.app_role, &config.across_role)?,
            zn_sql::across::held_migrations(&config.app_role, &config.across_role)?,
            // The install run makes every tenant's audit head and the log's partitions.
            zn_sql::audit::framework_migrations(
                &config.app_role,
                &config.audit_role,
                zn_sql::partition::Month::now(),
            )?,
        ];
        zn_server::migrate::run(db.owner_url(), &lists).await?;
        let control = Control::connect(&config.control_database_url).await?;
        let acme = control.create_tenant("Acme").await?;
        let installed =
            zn_server::startup::install(&config, &owner(&config)?, &control, db.db()).await?;
        let state = zn_server::state::AppState::new(
            db.db().clone(),
            control,
            installed.registry.clone(),
            std::time::Duration::from_secs(30),
            installed.holds.clone(),
        );
        let app = zn_server::app(
            state.clone(),
            std::time::Duration::from_secs(10),
            1024,
            |r| r,
        );
        assert_eq!(
            answer(&app, Method::GET, "x", "/health/ready").await?.0,
            StatusCode::OK
        );
        // The only tenant held (as a start would have refused): still ready, and no count anywhere.
        let hold = zn_install::Hold {
            tenant: acme,
            code: "ZN-M089".into(),
            message: "m".into(),
        };
        state.replace_holds(zn_server::admission::Holds::new(vec![hold], 1));
        assert_eq!(
            answer(&app, Method::GET, "x", "/health/ready").await?,
            (StatusCode::OK, None)
        );
        Ok(())
    })?
}
