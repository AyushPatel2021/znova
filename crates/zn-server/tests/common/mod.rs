//! The server against a real database: the demo fixture installed by the schema planner, two tenants
//! (`acme.test`, `beta.test`), and the router driven in-process as `zn_app`.
//!
//! The auth layer is replaced by a test layer: the header `x-test-user: <user>;<role>,<role>` becomes
//! the request's `Principal` for the tenant the host resolved to. Without the header there is none.
//! [`Server::signed`] runs the real one instead (`zn_server::with_auth`), with the auth tables and
//! [`DemoUsers`] as the principal source.
#![allow(dead_code, reason = "each test file uses a different subset")]

use std::error::Error;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::{Next, from_fn};
use axum::response::Response;
use serde_json::Value as Json;
use tower::ServiceExt;
use zn_auth::{Auth, AuthConfig, Principal, PrincipalSource};
use zn_engine::manifest::Manifest;
use zn_engine::physical::Catalog;
use zn_schema::{PlanInput, Retired};
use zn_server::state::AppState;
use zn_sql::admin::Admin;
use zn_sql::control::Control;
use zn_sql::ddl::{AppRole, set_lock_timeout};
use zn_sql::query::TenantId;
use zn_testkit::TestDb;

pub type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

pub const FIXTURE: &str = include_str!("../fixtures/demo.json");
pub const ACME: &str = "acme.test";
pub const BETA: &str = "beta.test";
/// A plain user of each tenant, another plain user, and a manager.
pub const USER: &str = "7;demo:user";
pub const OTHER: &str = "8;demo:user";
pub const MANAGER: &str = "9;demo:manager";

pub struct Server {
    pub db: TestDb,
    pub app: Router,
    pub state: AppState,
    pub acme: TenantId,
    pub beta: TenantId,
}

fn role_name(var: &str, default: &str) -> String {
    std::env::var(var).unwrap_or_else(|_| default.to_owned())
}

/// The application role plans grant to (zn-testkit's `ZN_TEST_PG_APP`).
pub fn app_role() -> Result<AppRole> {
    let name = role_name("ZN_TEST_PG_APP", "zn_app");
    Ok(AppRole::new(zn_sql::Ident::new(&name)?)?)
}

/// The control role (`ZN_TEST_PG_CONTROL`, `zn_control` as in `dev/initdb/01-roles.sql`).
pub fn control_role() -> Result<AppRole> {
    let name = role_name("ZN_TEST_PG_CONTROL", "zn_control");
    Ok(AppRole::new(zn_sql::Ident::new(&name)?)?)
}

/// The connection string of the control role for `db`: its application one with the user swapped.
pub fn control_url(db: &TestDb) -> Result<String> {
    let app = format!("user={}", app_role()?.ident().as_str());
    let control = format!("user={}", control_role()?.ident().as_str());
    if !db.app_url().contains(&app) {
        return Err(format!("no {app} in the application connection string").into());
    }
    Ok(db.app_url().replacen(&app, &control, 1))
}

/// Principals for [`Server::signed`]: users 7 and 8 are `demo:user`, 9 is `demo:manager`, in every
/// tenant; nobody else exists.
#[derive(Debug, Clone, Copy)]
pub struct DemoUsers;

impl PrincipalSource for DemoUsers {
    type Grants = ();

    fn grants(&self, _: &Principal) -> Self::Grants {}

    fn load(
        &self,
        _db: &zn_sql::Db,
        tenant: TenantId,
        user: i64,
    ) -> impl Future<Output = std::result::Result<Option<Principal>, zn_sql::DbError>> + Send {
        let role = match user {
            7 | 8 => Some("demo:user"),
            9 => Some("demo:manager"),
            _ => None,
        };
        std::future::ready(Ok(role.map(|role| Principal {
            tenant,
            user,
            roles: vec![role.to_owned()],
            company: 1,
            companies: vec![1],
            tz: zn_auth::UTC.to_owned(),
        })))
    }
}

/// Inserts the test principal named by `x-test-user`: `<id>;<roles, comma separated>`, then
/// optionally `;<time zone>` (`UTC` without one).
pub async fn test_principal(mut req: Request, next: Next) -> Response {
    let tenant = req.extensions().get::<TenantId>().copied();
    let user = req
        .headers()
        .get("x-test-user")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(';'))
        .and_then(|(id, roles)| Some((id.parse::<i64>().ok()?, roles.to_owned())));
    if let (Some(tenant), Some((user, roles))) = (tenant, user) {
        let (roles, tz) = roles.split_once(';').unwrap_or((&roles, zn_auth::UTC));
        req.extensions_mut().insert(std::sync::Arc::new(Principal {
            tenant,
            user,
            roles: roles.split(',').map(str::to_owned).collect(),
            company: 1,
            companies: vec![1],
            tz: tz.to_owned(),
        }));
    }
    next.run(req).await
}

/// The demo fixture's logic (`fixtures/demo.js`) on two engine threads.
pub fn demo_logic(manifests: &[Manifest]) -> Result<std::sync::Arc<zn_logic::Runtime>> {
    let registry = zn_server::load_registry(manifests, &Catalog::default(), false)?;
    let bundles = std::collections::HashMap::from([(
        "demo".to_owned(),
        include_str!("../fixtures/demo.js").to_owned(),
    )]);
    let config = zn_runtime::PoolConfig {
        threads: 2,
        ..zn_runtime::PoolConfig::default()
    };
    Ok(std::sync::Arc::new(zn_logic::Runtime::new(
        config, &registry, &bundles,
    )?))
}

/// Installs the fixture's tables as the owner, one op at a time like the executor.
async fn install(owner: &Admin) -> Result {
    let manifests: Vec<Manifest> = serde_json::from_str(FIXTURE)?;
    install_all(owner, &manifests).await
}

/// Installs the tables of `manifests` as the owner, one op at a time like the executor.
pub async fn install_all(owner: &Admin, manifests: &[Manifest]) -> Result {
    let plan = zn_schema::plan(&PlanInput {
        installed: &[],
        catalog: &Catalog::default(),
        target: manifests,
        retired: &Retired::default(),
        app_role: &app_role()?,
        path_indexes: Some(&std::collections::BTreeSet::new()),
        path_indexes_recorded: None,
        older_files: false,
        numbered_held: true,
        ids: zn_schema::Ids::Held,
        keep_path_indexes: false,
    })?;
    owner
        .script(&set_lock_timeout(plan.lock_timeout_ms))
        .await?;
    for step in &plan.steps {
        owner
            .script(&step.op.unit())
            .await
            .map_err(|e| format!("{}: {e}", step.note()))?;
    }
    Ok(())
}

impl Server {
    /// A fresh database with the control tables, the fixture and two tenants; the router with
    /// `deadline` as the request deadline and a 64 KiB body limit.
    pub async fn with_deadline(deadline: Duration) -> Result<Self> {
        Self::build(deadline, false, None, &[])
            .await
            .map(|(s, _)| s)
    }

    /// The server with the real auth layer and sign-in routes, and the [`zn_auth::Auth`] behind them
    /// (to set passwords).
    pub async fn signed() -> Result<(Self, Auth<DemoUsers>)> {
        let (s, auth) = Self::build(Duration::from_secs(10), true, None, &[]).await?;
        Ok((s, auth.ok_or("no auth")?))
    }

    /// The server whose request pool holds at most `cells` values per answer (`ZN_ANSWER_CELLS`).
    pub async fn with_answer_cells(cells: u64) -> Result<Self> {
        Self::with_pool(&|c| c.answer_cells = cells).await
    }

    /// The server whose request pool is the test pool's settings with `tune` applied (answer bytes
    /// and memory, `ZN_ANSWER_BYTES` and `ZN_ANSWER_MEMORY`).
    pub async fn with_pool(tune: &(dyn Fn(&mut zn_sql::DbConfig) + Sync)) -> Result<Self> {
        Self::build(Duration::from_secs(10), false, Some(tune), &[])
            .await
            .map(|(s, _)| s)
    }

    async fn build(
        deadline: Duration,
        signed: bool,
        tune: Option<&(dyn Fn(&mut zn_sql::DbConfig) + Sync)>,
        renames: &[Rename<'_>],
    ) -> Result<(Self, Option<Auth<DemoUsers>>)> {
        let db = TestDb::new("server", "SELECT 1").await?;
        let owner = Admin::connect(db.owner_url()).await?;
        // zn-testkit grants the owner's later tables to the application role by default privileges,
        // which a deployment never sets; without them the control tables stay out of its reach.
        let app = app_role()?;
        let app = app.ident().as_str();
        owner
            .script(&format!(
                "ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON TABLES FROM \"{app}\";\
                 ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON SEQUENCES FROM \"{app}\""
            ))
            .await?;
        let mut lists = vec![zn_server::migrate::control(&control_role()?)?];
        if signed {
            lists.push(zn_auth::framework_migrations(&app_role()?)?);
        }
        // `zn_guard` and the request keys the keyed writes use.
        lists.push(zn_sql::wave::framework_migrations(&app_role()?)?);
        lists.push(zn_sql::request_key::framework_migrations(&app_role()?)?);
        // The relaxed columns, their mark and the guard a trusted page carries, as a deployment's
        // install run and start migrate them.
        lists.push(vec![zn_sql::ddl::FrameworkMigration {
            id: zn_install::schema::RELAXED_MIGRATION,
            ops: zn_sql::control::relaxed_tables()?,
        }]);
        lists.push(zn_server::migrate::relaxed_reads(
            &control_role()?,
            &app_role()?,
        )?);
        // The filestore's tables, which a `file` field references (docs/decisions.md 7.8).
        lists.push(vec![zn_sql::ddl::FrameworkMigration {
            id: zn_sql::files::MIGRATION,
            ops: zn_sql::files::tables(&app_role()?)?,
        }]);
        // The delete jobs' tables, which every write checks (docs/decisions.md 2.2).
        lists.push(zn_sql::cascade::framework_migrations(&app_role()?)?);
        // The money functions every write of a money field calls (docs/decisions.md 7.20 part 4).
        lists.push(zn_sql::money::framework_migrations(&app_role()?)?);
        // The check pass's value rows, which every write's settle probes (2.2 part 3b step 4).
        let across = AppRole::new(zn_sql::Ident::new(zn_sql::across::DEFAULT_ACROSS_ROLE)?)?;
        lists.push(zn_sql::cascade::tenant_migrations(&app_role()?, &across)?);
        zn_server::migrate::run(db.owner_url(), &lists).await?;
        // Marked by a run of this framework with G a day, so the view is trusted for a day.
        owner
            .script(&format!(
                "INSERT INTO zn_relaxed_mark (name, release_id, wait_ms) \
                 VALUES ('framework', 1, {})",
                RELAXED_WAIT.as_millis()
            ))
            .await?;
        install(&owner).await?;
        let control = Control::connect(&control_url(&db)?).await?;
        zn_server::check_isolation(&control, &app_role()?, false).await?;
        let acme = control.create_tenant("Acme").await?;
        let beta = control.create_tenant("Beta").await?;
        control.add_host(ACME, acme).await?;
        control.add_host(BETA, beta).await?;
        if signed {
            // A password change writes its audit record: the log and both tenants' heads.
            audit_log(db.owner_url()).await?;
        }
        let (manifests, catalog) = renamed(renames)?;
        let registry = zn_server::load_registry(&manifests, &catalog, false)?;
        let pool = match tune {
            Some(tune) => {
                let mut config = zn_sql::DbConfig::requests(db.app_url());
                tune(&mut config);
                zn_sql::Db::connect(&config).await?
            }
            None => db.db().clone(),
        };
        let state = AppState::with_logic(
            pool,
            control,
            registry,
            // An hour, not the default 30 s: a long test (the answer budget walks 100 MiB) must not
            // cross an expiry, whose host read would be one more statement in a measured request.
            Duration::from_secs(3600),
            demo_logic(&manifests)?,
            zn_server::admission::Holds::none(),
        );
        // As a start leaves it: the relaxed columns read (none), trusted for a day, so continued
        // pages over required fields take the trusted path as they do while serving
        // (docs/decisions.md section 3 "A field made optional during a rolling deploy").
        let columns = zn_server::relaxed::start(&state, &relaxed_reading())
            .await
            .map_err(|e| format!("the relaxed columns: {e}"))?;
        assert_eq!(columns, 0);
        let auth = if signed {
            Some(Auth::new(
                db.db().clone(),
                DemoUsers,
                AuthConfig::default(),
            )?)
        } else {
            None
        };
        let app = match &auth {
            Some(a) => zn_server::app(state.clone(), deadline, 64 * 1024, zn_server::with_auth(a)),
            None => zn_server::app(state.clone(), deadline, 64 * 1024, |r| {
                r.layer(from_fn(test_principal))
            }),
        };
        let server = Self {
            db,
            app,
            state,
            acme,
            beta,
        };
        Ok((server, auth))
    }

    pub async fn new() -> Result<Self> {
        Self::with_deadline(Duration::from_secs(10)).await
    }

    /// Sends a request and returns the status, the headers and the JSON body (`null` when empty).
    pub async fn send(
        &self,
        req: Request<Body>,
    ) -> Result<(StatusCode, axum::http::HeaderMap, Json)> {
        let response = self.app.clone().oneshot(req).await?;
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), usize::MAX).await?;
        let body = if bytes.is_empty() {
            Json::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        // The golden check of the one-pass writer (C5b): every JSON answer is byte for byte what
        // writing its value tree gives (keys in byte order, compact, the same escapes).
        if !bytes.is_empty() && serde_json::to_vec(&body)? != bytes {
            return Err(format!(
                "the answer is not written as its value tree writes: {}",
                String::from_utf8_lossy(&bytes)
            )
            .into());
        }
        // No answer is written longer than zn-sql counted it for the byte budget and the answer
        // memory (`zn_server::records::undercounted`, counted across the test binary).
        let under = zn_server::records::undercounted();
        if under > 0 {
            return Err(format!("{under} answers written longer than counted").into());
        }
        Ok((status, headers, body))
    }

    /// `method path` on `host` as `user` (`None`: not signed in) with an optional JSON body.
    pub async fn call(
        &self,
        method: Method,
        host: &str,
        path: &str,
        user: Option<&str>,
        body: Option<&Json>,
    ) -> Result<(StatusCode, Json)> {
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, host);
        if let Some(u) = user {
            req = req.header("x-test-user", u);
        }
        let req = match body {
            Some(b) => req
                .header(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                )
                .body(Body::from(b.to_string()))?,
            None => req.body(Body::empty())?,
        };
        let (status, _, json) = self.send(req).await?;
        Ok((status, json))
    }

    /// `POST /api/v1/models/{model}/{verb}` on `host` as `user`.
    pub async fn post(
        &self,
        host: &str,
        user: &str,
        model: &str,
        verb: &str,
        body: &Json,
    ) -> Result<(StatusCode, Json)> {
        let path = format!("/api/v1/models/{model}/{verb}");
        self.call(Method::POST, host, &path, Some(user), Some(body))
            .await
    }

    /// Creates a record and returns its id; fails unless the answer is `201`.
    pub async fn create(&self, host: &str, user: &str, model: &str, values: &Json) -> Result<i64> {
        let (status, body) = self
            .post(
                host,
                user,
                model,
                "records",
                &serde_json::json!({ "values": values }),
            )
            .await?;
        if status != StatusCode::CREATED {
            return Err(format!("create {model}: {status} {body}").into());
        }
        body["record"]["id"]
            .as_i64()
            .ok_or_else(|| format!("no id in {body}").into())
    }

    /// `GET` one record.
    pub async fn get(
        &self,
        host: &str,
        user: &str,
        model: &str,
        id: i64,
    ) -> Result<(StatusCode, Json)> {
        let path = format!("/api/v1/models/{model}/records/{id}");
        self.call(Method::GET, host, &path, Some(user), None).await
    }

    /// `PATCH` one record.
    pub async fn patch(
        &self,
        host: &str,
        user: &str,
        model: &str,
        id: i64,
        body: &Json,
    ) -> Result<(StatusCode, Json)> {
        let path = format!("/api/v1/models/{model}/records/{id}");
        self.call(Method::PATCH, host, &path, Some(user), Some(body))
            .await
    }

    /// `DELETE` one record.
    pub async fn delete(
        &self,
        host: &str,
        user: &str,
        model: &str,
        id: i64,
    ) -> Result<(StatusCode, Json)> {
        let path = format!("/api/v1/models/{model}/records/{id}");
        self.call(Method::DELETE, host, &path, Some(user), None)
            .await
    }

    /// Runs `sql` as the owner (arranging data only).
    pub async fn owner(&self, sql: &str) -> Result {
        Admin::connect(self.db.owner_url())
            .await?
            .script(sql)
            .await?;
        Ok(())
    }
}

/// Whether some session of this test's database waits for another transaction's row lock (seen in
/// `pg_locks`; `transactionid` locks carry no database, so the waiting session's database is checked:
/// the race tests run in parallel, each in its own database).
pub async fn someone_waits_for_a_row(s: &Server) -> bool {
    s.owner(
        "DO $zn$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
         WHERE NOT l.granted AND l.locktype = 'transactionid' AND a.datname = current_database()) \
         THEN RAISE EXCEPTION 'nobody waits'; END IF; END $zn$",
    )
    .await
    .is_ok()
}

/// The `(status, code, pointer)` of an error answer.
pub fn err(answer: &(StatusCode, Json)) -> (StatusCode, &str, Option<&str>) {
    (
        answer.0,
        answer.1["code"].as_str().unwrap_or("<no code>"),
        answer.1["pointer"].as_str(),
    )
}

pub mod jobs;
pub mod serve;
pub mod settle;
pub mod shop;

// ── renamed fields (C5b: answers counted under the names they are written with) ──

/// A field of the fixture renamed after install: `(model, field, new name)`.
pub type Rename<'a> = (&'a str, &'a str, &'a str);

/// The fixture with `renames` applied, and the catalog that keeps each renamed field's column
/// (its installed name), as a rename does.
fn renamed(renames: &[Rename<'_>]) -> Result<(Vec<Manifest>, Catalog)> {
    use zn_engine::physical::{FieldKey, ModelKey};
    let mut manifests: Vec<Manifest> = serde_json::from_str(FIXTURE)?;
    let mut catalog = Catalog::default();
    for &(model, field, to) in renames {
        let m = manifests
            .iter_mut()
            .find_map(|man| {
                let module = man.module.name.clone();
                man.models
                    .iter_mut()
                    .find(|m| m.id == model)
                    .map(|m| (module, m))
            })
            .ok_or_else(|| format!("no model {model}"))?;
        let (module, m) = m;
        let stable = m.stable_id;
        let f = m
            .fields
            .iter_mut()
            .find(|f| f.name == field)
            .ok_or_else(|| format!("no field {field}"))?;
        to.clone_into(&mut f.name);
        catalog.insert_column(
            FieldKey {
                model: ModelKey {
                    module: module.clone(),
                    stable_id: stable,
                },
                declared_by: module,
                stable_id: f.stable_id,
            },
            zn_sql::Ident::new(field)?,
        );
    }
    Ok((manifests, catalog))
}

impl Server {
    /// [`Server::with_pool`] over the fixture with `renames` applied after install: each renamed
    /// field keeps its column and is read and written under its new name.
    pub async fn with_renamed(
        tune: &(dyn Fn(&mut zn_sql::DbConfig) + Sync),
        renames: &[Rename<'_>],
    ) -> Result<Self> {
        Self::build(Duration::from_secs(10), false, Some(tune), renames)
            .await
            .map(|(s, _)| s)
    }
}

/// The configuration of `s`'s database, for `zn_server::migrate::lists`.
pub fn config(s: &Server) -> Result<zn_server::config::Config> {
    let vars: std::collections::HashMap<&str, String> = [
        ("ZN_DATABASE_URL", s.db.app_url().to_owned()),
        ("ZN_ADMIN_DATABASE_URL", s.db.owner_url().to_owned()),
        ("ZN_CONTROL_DATABASE_URL", control_url(&s.db)?),
        ("ZN_MODULE_PATH", env!("CARGO_MANIFEST_DIR").to_owned()),
        ("ZN_APP_ROLE", app_role()?.ident().as_str().to_owned()),
        (
            "ZN_CONTROL_ROLE",
            control_role()?.ident().as_str().to_owned(),
        ),
    ]
    .into_iter()
    .collect();
    Ok(zn_server::config::Config::from_vars(|k| {
        vars.get(k).cloned()
    })?)
}

/// How the test server reads its relaxed-column view: G a day, as the mark says, and the default
/// range statement timeout.
pub const RELAXED_WAIT: Duration = Duration::from_hours(24);

#[must_use]
pub fn relaxed_reading() -> zn_server::relaxed::Reading {
    zn_server::relaxed::Reading {
        deadline: Duration::from_secs(10),
        wait: RELAXED_WAIT,
        statement: Duration::from_secs(8),
    }
}

/// An operator's command setting a password of a `base:user` record, outside a request.
pub fn by() -> Result<zn_auth::SetBy<'static>> {
    Ok(zn_auth::SetBy {
        actor: None,
        via: zn_sql::audit::Via::cli("tests")?,
        model: "base:user",
        host: None,
    })
}

/// The audit log's migrations, applied after the tenants exist, so its backfill makes each
/// tenant's head as an install run would (docs/decisions.md 7.7).
pub async fn audit_log(owner_url: &str) -> Result {
    let audit_role = role_name("ZN_TEST_PG_AUDIT", zn_sql::audit_role::DEFAULT_AUDIT_ROLE);
    let audit_role = AppRole::new(zn_sql::Ident::new(&audit_role)?)?;
    let list = zn_sql::audit::framework_migrations(
        &app_role()?,
        &audit_role,
        zn_sql::partition::Month::now(),
    )?;
    zn_server::migrate::run(owner_url, &[list]).await?;
    Ok(())
}
