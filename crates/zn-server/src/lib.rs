//! The HTTP server of znova: wiring only, no business logic (`docs/structure.md` section 2).
//!
//! Layers, outermost first: hardening (security headers, the request deadline, the body limit), then
//! for `/api/v1` the client address ([`zn_auth::http::ClientIp`]), the tenant layer (host to tenant,
//! `404` for an unknown host), the admission layer (`503` for a tenant held after its shipped data
//! failed, `404` like an unknown host for a suspended one; [`admission`] is the one check every
//! channel makes), then the auth layer (inserts the `zn_auth::Principal`; plugged in
//! through `protect`, [`with_auth`] in production, with the sign-in routes under `/api/v1/auth`), then
//! on the record routes the tenant's request slots ([`inflight`], `503 ZN-H441` above its share),
//! then the handlers, which turn the principal into a [`caller::Caller`] and go through
//! `Compiler::scope` for every read and write. Health checks sit outside the tenant layer.
//!
//! Startup ([`serve`]): by default no owner connection at all: the control connection as the control
//! role reads the installed schema version in one statement and the start waits, not ready
//! (`ZN-H495`), until `zn migrate` installed a schema this release serves ([`schema`]); with
//! `ZN_MIGRATE_ON_START=on`, framework migrations and the module install (`zn_install`, the only way
//! modules reach the database, on its own short-lived pool) run first as the owner, whose URL and
//! connections are dropped before serving. Then a refusal to start when the application role can
//! reach a control table, the pools' limits checked against each other and the request deadline
//! (`ZN-S326`), the request pool as the application role, the installed modules into a registry,
//! then serving until SIGTERM or Ctrl-C, letting requests in
//! flight finish. One [`stop::Stop`] listens for both signals from the first line of [`serve`], so a
//! stop during any step of the start ends it there. Both listeners run [`listener`]'s accept loop
//! (connection slots, head and idle timeouts). The job worker ([`jobs`]) runs beside the listener over every tenant until the
//! same signal, on its own pool; the held tenants are read again every `ZN_HOLDS_REFRESH_MS`
//! ([`holds`]), one statement, so both see a hold an install run makes or removes while serving, and
//! the host change log every `ZN_TENANT_REFRESH_MS` ([`tenant::changes`]), so a tenant suspended or a
//! host removed in another process stops resolving without waiting for the host cache's TTL, and the
//! suspended tenants every `ZN_SUSPENDED_REFRESH_MS` ([`suspended`]), which the admission check of
//! every channel reads. Every
//! connection carries its lane's server-side bounds
//! (`docs/decisions.md` section 8, "Limits per lane"); each API request runs in a span naming its
//! route, so a database bound that bites is logged with the route, the lane and the SQLSTATE.

pub mod admission;
pub mod caller;
pub mod clock;
pub mod config;
pub mod error;
pub mod harden;
pub mod health;
pub mod holds;
pub mod inflight;
pub mod jobs;
pub mod listener;
pub mod local;
pub mod logging;
pub mod metrics;
pub mod migrate;
pub mod observe;
pub mod principal;
pub mod proxy;
pub mod records;
pub mod schema;
pub mod startup;
pub mod state;
pub mod tenant;
pub mod zones;

// Appended: the partition headroom while serving (docs/decisions.md 7.7).
pub mod partitions;

// Appended: the suspended tenants the admission check reads (docs/decisions.md 7.1).
pub mod suspended;

// Appended: the columns install runs made nullable, which keyset pages read (docs/decisions.md
// section 3 "A field made optional during a rolling deploy").
pub mod relaxed;

// Appended: the upload route (docs/decisions.md 7.8).
pub mod files;

// Appended: writes per principal (docs/decisions.md 8 "Writes per principal").
pub mod writes;

// Appended: the delete job (docs/decisions.md 2.2 "Deletes too big for one request", #833).
pub mod cascade;

// Appended: the shutdown signals, from the first line of a start to its end (#1004).
pub mod stop;

use std::fmt;
use std::net::SocketAddr;
use std::time::Duration;

use axum::Router;
use axum::extract::{ConnectInfo, DefaultBodyLimit, MatchedPath, Request, State};
use axum::middleware::{Next, from_fn, from_fn_with_state};
use axum::response::Response;
use axum::routing::get;
use tracing::Instrument as _;
use zn_auth::http::ClientIp;
use zn_auth::{Auth, AuthConfig, AuthError, Principal, PrincipalSource};
use zn_engine::manifest::Manifest;
use zn_engine::physical::Catalog;
use zn_engine::registry::Registry;
use zn_sql::control::Control;
use zn_sql::query::TenantId;
use zn_sql::{Db, DbError, Limits};

use crate::config::Config;
pub use crate::startup::check_isolation;
use crate::state::AppState;
use crate::stop::{Ended, Stop};

/// The application: health checks, and the record API under `/api/v1` behind the tenant layer and
/// whatever `protect` adds (the auth layer and its routes). `protect` receives the API router with
/// its state applied; without an auth layer every API request is `401`. Requests are observed with
/// the default [`observe::Settings`].
pub fn app(
    state: AppState,
    deadline: Duration,
    body_limit: usize,
    protect: impl FnOnce(Router) -> Router,
) -> Router {
    app_with(
        state,
        deadline,
        body_limit,
        observe::Settings::default(),
        protect,
    )
}

/// [`app`] with the request observation `settings` ([`observe`]): its layer outermost, so a request
/// cut by the deadline is seen with its answer; the route named once matched, the tenant once the
/// tenant layer resolved it (also for a held tenant), the user behind the auth layer.
pub fn app_with(
    state: AppState,
    deadline: Duration,
    body_limit: usize,
    settings: observe::Settings,
    protect: impl FnOnce(Router) -> Router,
) -> Router {
    let api = protect(
        records::routes()
            .route_layer(from_fn(route_span))
            .route_layer(from_fn(observe::principal))
            // Inside the request slots: a request refused a slot spends no write token.
            .route_layer(from_fn_with_state(state.clone(), writes::layer))
            .route_layer(from_fn_with_state(state.clone(), inflight::layer))
            // Uploads hold their own slots (`ZN_FILES_UPLOADS`), not a request slot, and a write
            // layer of their own.
            .merge(
                files::routes()
                    .route_layer(from_fn(route_span))
                    .route_layer(from_fn(observe::principal))
                    .route_layer(from_fn_with_state(state.clone(), writes::layer)),
            )
            // The jobs route: a read, so no write layer.
            .merge(
                cascade::route::routes()
                    .route_layer(from_fn(route_span))
                    .route_layer(from_fn(observe::principal))
                    .route_layer(from_fn_with_state(state.clone(), inflight::layer)),
            )
            .with_state(state.clone()),
    )
    .layer(from_fn_with_state(state.clone(), admission::layer))
    .layer(from_fn(observe::tenant))
    .layer(from_fn_with_state(state.clone(), tenant::layer))
    .layer(from_fn_with_state(state.clone(), client_ip));
    Router::new()
        .route("/health/live", get(health::live))
        .route("/health/ready", get(health::ready))
        .with_state(state)
        .nest("/api/v1", api)
        .route_layer(from_fn(records::key::other_routes))
        .route_layer(from_fn(observe::route))
        .fallback(harden::no_route)
        .method_not_allowed_fallback(harden::no_method)
        .layer(DefaultBodyLimit::max(body_limit))
        .layer(from_fn_with_state(deadline, harden::layer))
        .layer(from_fn_with_state(settings, observe::layer))
}

/// A startup failure, with a stable code.
#[derive(Debug)]
pub enum StartError {
    /// `ZN-H430`.
    Config(config::ConfigError),
    /// `ZN-H431`.
    Migrate(migrate::MigrateError),
    /// `ZN-H432`: the installed modules do not load into a registry.
    Manifests(String),
    /// `ZN-H433`: the listen address cannot be bound, or serving failed.
    Serve(String),
    /// `ZN-H434`: the application role (`role`), a role it is a member of, or `PUBLIC` holds a
    /// right on `object`, outside its own set (docs/decisions.md 7.1 "Own sets, not lists of what
    /// is refused"): a control relation, a view, or any other relation or function the migrations
    /// do not grant it.
    Exposed { role: String, object: String },
    /// `ZN-H435`: the request pool connects as the wrong role, a superuser or a `BYPASSRLS` role.
    PoolRole(String),
    /// The sign-in machinery cannot start, with its own `ZN-A` code.
    Auth(AuthError),
    /// The modules could not be installed or upgraded, with the executor's own `ZN-M` code.
    Install(zn_install::InstallError),
    /// `ZN-H436`: the installed modules are a dev build (files switched off in `module.ts`) and the
    /// database is not flagged `dev`.
    DevBuild(Vec<String>),
    /// `ZN-H437`: a module's logic bundle does not compile or the logic engine cannot start.
    Logic(String),
    /// A database error with its own `ZN-S` code (the pool or control connection).
    Db(DbError),
    /// `ZN-H439`: every tenant (at least one) is held after its data could not be moved.
    AllHeld { tenants: usize, codes: Vec<String> },
    /// `ZN-H440`: the job worker cannot be built from the installed schedules.
    Jobs(String),
    /// `ZN-H497`: the across role (`ZN_ACROSS_ROLE`) is missing or could be used to read across
    /// tenants (why).
    Across { role: String, why: String },
    /// The master key file (`ZN_KEY_FILE`) is unusable, or the key check could not be read, with
    /// stored secrets' own `ZN-G` code (docs/decisions.md 7.6); a wrong key does not stop the start.
    Secret(zn_secret::SecretError),
    /// `ZN-H512`: the suspended tenants could not be read at start ([`suspended::start`]); a CLI
    /// command that builds the server state is refused with it too.
    Suspended(suspended::Failed),
    /// `ZN-H520`: the control connection (`ZN_CONTROL_DATABASE_URL`) runs as another role than
    /// `ZN_CONTROL_ROLE`, or as one that could escape row-level security.
    ControlRole(String),
    /// `ZN-H521`: the role of a connection (`setting` names it), a role it is a member of, or
    /// `PUBLIC` may `UPDATE`, `DELETE`, `MAINTAIN` or `TRUNCATE` `table`, append-only for that role,
    /// or `INSERT` into it when it is read only (docs/decisions.md 7.1 "Append-only tables stay
    /// append-only").
    AppendOnly {
        setting: &'static str,
        role: String,
        table: String,
    },
    /// `ZN-H522`: the request pool's role, a role it is a member of, or `PUBLIC` holds `TRUNCATE`
    /// or `MAINTAIN` on `table`, under the tenant policy, which row-level security does not filter.
    TenantTruncate { role: String, table: String },
    /// `ZN-H523`: the role of a connection (`setting` names it), a role it is a member of, or
    /// `PUBLIC` holds `TRIGGER` on `table` (docs/decisions.md 7.1 "No trigger right on any table").
    Trigger {
        setting: &'static str,
        role: String,
        table: String,
    },
    /// `ZN-H524`: a default privilege gives the role of a connection (`setting` names it), a role
    /// it is a member of, or `PUBLIC` a right on objects made later that the role must not hold
    /// (for the application role what `ZN-H521` to `ZN-H523` refuse on the tables that exist; for
    /// the control role any right on tables or sequences and `EXECUTE` on functions); `revoke` is
    /// the statement that undoes it (docs/decisions.md 7.1 "No trigger right on any table").
    DefaultGrant {
        setting: &'static str,
        role: String,
        revoke: String,
    },
    /// `ZN-H665`: the audit role (`ZN_AUDIT_ROLE`) is missing while a writer is due, or could act
    /// beyond its writers (why; docs/decisions.md 7.7 "Writer definers").
    Audit { role: String, why: String },
    /// `ZN-H666`: a writer of `zn_sql::ddl::WRITERS` is missing or unlike its entry, or the audit
    /// role owns another object (why).
    Writers { role: String, why: String },
    /// The outbound HTTP client cannot be built, with egress's own `ZN-G` code (`ZN-G820`: the
    /// system's root certificates cannot be loaded; its settings were checked with the rest).
    Egress(zn_egress::EgressError),
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(e) => e.fmt(f),
            Self::Migrate(e) => e.fmt(f),
            Self::Manifests(m) => {
                write!(f, "ZN-H432: the installed modules cannot be loaded: {m}")
            }
            Self::Serve(m) => write!(f, "ZN-H433: cannot serve: {m}"),
            Self::Exposed { role, object } => f.write_str(&exposed(role, object)),
            Self::Db(e) => e.fmt(f),
            Self::PoolRole(m) => write!(
                f,
                "ZN-H435: row-level security would not apply to the request pool: {m}"
            ),
            Self::Auth(e) => e.fmt(f),
            Self::Install(e) => e.fmt(f),
            Self::DevBuild(modules) => write!(
                f,
                "ZN-H436: {} is a dev build (files switched off in module.ts) and this database is \
                 not a dev database; re-enable the files and rebuild",
                modules.join(", ")
            ),
            Self::Logic(m) => write!(f, "ZN-H437: the module logic cannot start: {m}"),
            Self::AllHeld { tenants, codes } => f.write_str(&all_held(*tenants, codes)),
            Self::Jobs(m) => write!(f, "ZN-H440: the job worker cannot start: {m}"),
            Self::Across { role, why } => write!(
                f,
                "ZN-H497: ZN_ACROSS_ROLE {role:?} cannot own the cross-tenant functions: {why}"
            ),
            Self::Secret(e) => e.fmt(f),
            Self::Suspended(e) => write!(
                f,
                "{e}; refused, since a suspended tenant could not be told apart"
            ),
            Self::ControlRole(m) => write!(
                f,
                "ZN-H520: the control connection must run as the control role alone: {m}"
            ),
            Self::AppendOnly {
                setting,
                role,
                table,
            } => write!(
                f,
                "ZN-H521: {setting} {role:?}, a role it is a member of, or PUBLIC may UPDATE, DELETE, \
                 MAINTAIN or TRUNCATE {table}, a table append-only for it, or INSERT into it when it \
                 is read only (a later GRANT gave a right back); revoke UPDATE, DELETE, MAINTAIN and \
                 TRUNCATE on {table}, and INSERT when it is read only, from each of them, and \
                 pg_write_all_data and pg_maintain from the role"
            ),
            Self::TenantTruncate { role, table } => write!(
                f,
                "ZN-H522: ZN_APP_ROLE {role:?}, a role it is a member of, or PUBLIC may MAINTAIN or \
                 TRUNCATE {table}, a table under the tenant policy, and row-level security applies to \
                 neither (TRUNCATE removes every tenant's rows, MAINTAIN may rewrite the table under \
                 a lock every tenant waits on); revoke TRUNCATE and MAINTAIN on {table} from each of them, and pg_maintain \
                 from the role"
            ),
            Self::Trigger {
                setting,
                role,
                table,
            } => write!(
                f,
                "ZN-H523: {setting} {role:?}, a role it is a member of, or PUBLIC holds TRIGGER on \
                 {table}: a trigger it attached would run in every later statement on {table}, the \
                 owner's too, with that statement's rights; revoke TRIGGER on {table} from each of them"
            ),
            Self::DefaultGrant {
                setting,
                role,
                revoke,
            } => write!(
                f,
                "ZN-H524: {setting} {role:?}, a role it is a member of, or PUBLIC is given a right it \
                 must not hold on every object a role creates later, by a default privilege (the \
                 application role: TRIGGER, TRUNCATE or MAINTAIN on tables, or UPDATE or DELETE \
                 through another role; the control role: any right on tables or sequences, EXECUTE \
                 on functions): what zn migrate or the install creates after this check would carry \
                 it; undo it with: {revoke}"
            ),
            Self::Audit { role, why } => write!(
                f,
                "ZN-H665: ZN_AUDIT_ROLE {role:?} cannot own the writer definers: {why}"
            ),
            Self::Writers { role, why } => write!(
                f,
                "ZN-H666: the writer definers of ZN_AUDIT_ROLE {role:?} are not in place: {why}"
            ),
            Self::Egress(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for StartError {}

/// The registry of the installed `manifests`, their physical names resolved through `catalog` (the
/// installed schema release). Every registry warning is logged. A dev build (`module.disabled`) is
/// served only on a database flagged `dev`, with a `ZN-E186` warning.
///
/// # Errors
/// `ZN-H432` with the first error finding; `ZN-H436` for a dev build on a database that is not `dev`.
pub fn load_registry(
    manifests: &[Manifest],
    catalog: &Catalog,
    dev: bool,
) -> Result<Registry, StartError> {
    let registry = Registry::load(manifests, catalog).map_err(|findings| {
        let first = findings
            .iter()
            .find(|f| f.is_error())
            .map_or_else(String::new, |f| {
                format!("{} {}{}: {}", f.code, f.module, f.pointer, f.message)
            });
        StartError::Manifests(format!("{} finding(s); first: {first}", findings.len()))
    })?;
    for w in registry.warnings() {
        tracing::warn!(code = w.code, module = %w.module, pointer = %w.pointer, "{}", w.message);
    }
    if registry.has_disabled() {
        let modules: Vec<String> = registry
            .modules()
            .iter()
            .filter(|m| !m.disabled.is_empty())
            .map(|m| m.name.clone())
            .collect();
        if !dev {
            return Err(StartError::DevBuild(modules));
        }
        tracing::warn!(
            code = "ZN-E186",
            modules = %modules.join(", "),
            "serving a dev build: files are switched off in module.ts"
        );
    }
    Ok(registry)
}

/// Runs the server until a shutdown signal. The owner URL is taken out of `config` first, so the
/// served configuration never holds it. With `ZN_MIGRATE_ON_START=on` the start migrates as the owner
/// (refused beside another instance, `ZN-H496`) and drops the URL and every owner connection before
/// serving; otherwise an owner URL refuses the start (`ZN-H503`), and the server holds no owner
/// credentials, serves only a schema this release can run against, and waits not ready
/// (`ZN-H495`) until `zn migrate` ran ([`schema`]; docs/decisions.md section 5 "Migrations run
/// outside server startup").
///
/// The signals are listened for before any work, by one [`Stop`] that lives as long as this call. One
/// that comes during the start drops the start where it stands, whatever step that is: its
/// connections close, so Postgres rolls back what they had open, and a migration it ran is
/// continued by the next run, as after a kill. One that comes while serving lets the requests in
/// flight and the running jobs finish within their graces. The caller ends the runtime with what
/// this returns ([`Ended::close`]).
///
/// # Errors
/// [`StartError`] when the start fails: nothing was served ([`Ended::Starting`]).
pub async fn serve(config: Config) -> Result<Ended, StartError> {
    let mut stop = Stop::listen();
    let grace = config.listeners.grace;
    let ready = tokio::select! {
        biased;
        _ = stop.recv() => {
            tracing::info!("shutting down: stopped during the start, nothing was served");
            return Ok(Ended::Starting);
        }
        ready = Box::pin(start(config)) => ready?,
    };
    let signalled = Box::pin(ready.serve(stop)).await;
    Ok(Ended::Serving { signalled, grace })
}

/// Everything before serving: what is left to do cannot fail.
async fn start(config: Config) -> Result<Ready, StartError> {
    let (config, owner) = config.split_owner();
    process_limits(&config)?;
    // Read first, so a missing or bad token file refuses to start before any work.
    let token = config
        .observe
        .metrics_token_file
        .as_deref()
        .map(metrics::Token::read)
        .transpose()
        .map_err(StartError::Config)?;
    // The master key file too, before the database: a bad one refuses the start at once, not after
    // the schema wait (its check against the stored value comes once the schema fits).
    let key = zn_secret::Keys::load(&config.secrets).map_err(StartError::Secret)?;
    // The breached list is a choice the start needs and the other commands do not: a list or
    // `off`, refused before any database work (`ZN-A623`; docs/decisions.md 7.9 "As built, PR 1").
    config.breached_choice().map_err(StartError::Config)?;
    let lists = migrate::lists(&config).map_err(StartError::Migrate)?;
    if config.migrate_on_start {
        let Some(owner) = owner else {
            return Err(StartError::Config(config::ConfigError {
                var: "ZN_ADMIN_DATABASE_URL",
                reason: "ZN-H500: is required with ZN_MIGRATE_ON_START=on".to_owned(),
            }));
        };
        let (control, pool, installed) = Box::pin(migrated(&config, owner, &lists)).await?;
        return Box::pin(run(config, control, pool, installed, None, token, key)).await;
    }
    if owner.is_some() {
        // A server never gets owner rights by forgetting a setting (decisions 5).
        return Err(StartError::Config(config::ConfigError {
            var: "ZN_ADMIN_DATABASE_URL",
            reason: "ZN-H503: is set while ZN_MIGRATE_ON_START is off: a server that does not \
                     migrate holds no owner credentials; remove it from the server's environment \
                     (only zn migrate reads it) or set ZN_MIGRATE_ON_START=on"
                .to_owned(),
        }));
    }
    let ids = migrate::ids(&lists);
    let (control, ledger) = control_connection(&config, &ids).await?;
    let modules = checked_modules(&config).await?;
    let manifests: Vec<Manifest> = modules.iter().map(|m| m.manifest.clone()).collect();
    let (served, listener, ledger) = match schema::check(&control, &ids, &manifests).await {
        schema::Check::Ready(served) => (served, None, ledger),
        first => {
            let (served, bound) =
                Box::pin(wait_for_schema(&config, &control, &ids, &manifests, first)).await?;
            // Checked first against the schema as it was: the append-only and tenant tables
            // `zn migrate` made since are judged now (R-rights2), and the writers its
            // migrations created read again, two more statements in one round trip.
            let writers = zn_sql::audit_role::writer_migrations();
            let (ledger, ()) = tokio::try_join!(
                async { control.ledger(&ids, &writers).await.map_err(StartError::Db) },
                startup::check_control(
                    &control,
                    &config.control_role,
                    &config.app_role,
                    !served.newer.is_empty(),
                ),
            )?;
            (served, Some(bound), ledger)
        }
    };
    let pool = Box::pin(checked_pool(
        &config,
        &control,
        &ledger.writers,
        !served.newer.is_empty(),
    ))
    .await?;
    let installed = Box::pin(startup::attach(&control, &pool.db, modules, served)).await?;
    Box::pin(run(config, control, pool, installed, listener, token, key)).await
}

/// A start whose schema does not fit yet (`first`): binds the API listener and serves the waiting
/// router ([`schema::waiting`]) while it checks again, until the schema fits: what to serve and the
/// listener, still bound.
async fn wait_for_schema(
    config: &Config,
    control: &Control,
    ids: &[&str],
    manifests: &[Manifest],
    first: schema::Check,
) -> Result<(schema::Served, listener::Listener), StartError> {
    let bound = bind(config.listen, config.listeners.api(), "")
        .await
        .map_err(StartError::Serve)?;
    tracing::info!(listen = %config.listen, "listening, not ready until the database schema fits");
    let failed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let router = schema::waiting(
        config.request_timeout,
        config.body_limit,
        std::sync::Arc::clone(&failed),
    );
    let fits = schema::wait(
        control,
        ids,
        manifests,
        config.schema_check_max,
        &first,
        &failed,
    );
    let (bound, served) = bound.serve_until(router, fits).await;
    Ok((served, bound))
}

/// The start of `ZN_MIGRATE_ON_START=on`: the framework migrations as the owner (refused beside
/// another instance), the control connection and the checked request pool opened while the lock is
/// still held (so an instance starting next counts them), then the install executor on its own
/// short-lived pool. `owner` is dropped on return, with every owner connection: the served process
/// holds none.
async fn migrated(
    config: &Config,
    owner: config::OwnerUrl,
    lists: &[Vec<zn_sql::ddl::FrameworkMigration>],
) -> Result<(Control, CheckedPool, startup::Installed), StartError> {
    let (alone, applied) = migrate::run_alone(
        owner.as_str(),
        lists,
        config.install.lock_wait,
        config.install.concurrent_lock,
    )
    .await
    .map_err(StartError::Migrate)?;
    tracing::info!(count = applied.len(), "framework migrations up to date");
    // Opened under the lock: a failure drops `alone`, whose session ends and frees the lock.
    // A newer release may have migrated before this one (a rollback in development): its
    // cross-tenant functions and marked objects are then tolerated, as a start without migrating
    // does.
    let (control, ledger) = control_connection(config, &migrate::ids(lists)).await?;
    let pool = Box::pin(checked_pool(
        config,
        &control,
        &ledger.writers,
        ledger.newer,
    ))
    .await?;
    alone.unlock().await.map_err(StartError::Migrate)?;
    // The executor's pages may take minutes: its own pool on the install bounds, closed once done.
    let install_db = Db::connect(&config.install_pool())
        .await
        .map_err(StartError::Db)?;
    startup::check_pool(&install_db, &config.app_role).await?;
    let installed = startup::install(config, &owner, &control, &install_db).await?;
    drop(install_db);
    drop(owner);
    Ok((control, pool, installed))
}

/// The control connection as the control role, named like every connection of a server, checked
/// to run as `ZN_CONTROL_ROLE` alone (`ZN-H520`) before anything but the ledger reads through it,
/// and the ledger ([`Control::ledger`]): whether a newer release migrated (it holds a migration
/// `ids` do not name), which the check reads first since the catalog's marks count only then
/// (docs/decisions.md 7.1 "Own sets read from the catalog"), and in the same statement the writer
/// migrations it holds, for the audit role's check (7.7 "Writer definers"). Two statements, one
/// after the other (rule 17; the count is pinned in `tests/startup.rs`). Public for that test.
///
/// # Errors
/// `ZN-H520` and what [`startup::check_control`] refuses with, or the database error of one.
pub async fn control_connection(
    config: &Config,
    ids: &[&str],
) -> Result<(Control, zn_sql::control::Ledger), StartError> {
    let control = Control::connect_named(
        &config.control_database_url,
        Limits::CONTROL,
        zn_sql::control::SERVER_APPLICATION,
    )
    .await
    .map_err(StartError::Db)?;
    let writers = zn_sql::audit_role::writer_migrations();
    let ledger = control
        .ledger(ids, &writers)
        .await
        .map_err(StartError::Db)?;
    startup::check_control(
        &control,
        &config.control_role,
        &config.app_role,
        ledger.newer,
    )
    .await?;
    Ok((control, ledger))
}

/// The modules on `ZN_MODULE_PATH`, each bundle checked as `zn migrate` checks it (its SHA-256, a
/// trial load, its exports), off the async reactor since the trial load runs its code.
async fn checked_modules(config: &Config) -> Result<Vec<zn_install::Module>, StartError> {
    let modules = zn_install::load_path(&config.module_path).map_err(StartError::Install)?;
    tokio::task::spawn_blocking(move || {
        for module in &modules {
            zn_install::bundle::check(module)?;
        }
        Ok(modules)
    })
    .await
    .map_err(|e| StartError::Logic(zn_sql::task::stopped(&e).to_owned()))?
    .map_err(StartError::Install)
}

/// The isolation checks, the pools' limits, and the request pool checked with the across role and
/// the audit role (`writers`: the writer migrations the ledger holds, [`control_connection`]'s;
/// `newer`: a newer release migrated, [`startup::check_across_role`]). The isolation check's two
/// statements on the control connection, then the three pool checks together in one round trip (rule 17; the count is pinned
/// in `tests/startup.rs`). Public for that test.
///
/// # Errors
/// What each check refuses with, or the database error of one.
pub async fn checked_pool(
    config: &Config,
    control: &Control,
    writers: &[String],
    newer: bool,
) -> Result<CheckedPool, StartError> {
    check_isolation(control, &config.app_role, newer).await?;
    let requests = config.request_pool();
    requests
        .check_requests(config.request_timeout)
        .map_err(StartError::Db)?;
    config
        .job_pool()
        .check_jobs(zn_jobs::Config::default().lease)
        .map_err(StartError::Db)?;
    let db = Db::connect(&requests).await.map_err(StartError::Db)?;
    // The statements go out together: the role checks cost no round trip of their own.
    let ((), schema, ()) = tokio::try_join!(
        startup::check_pool(&db, &config.app_role),
        startup::check_across_role(&db, &config.across_role, &config.audit_role, newer),
        startup::check_audit_role(
            &db,
            &config.audit_role,
            &config.control_role,
            writers,
            newer
        ),
    )?;
    Ok(CheckedPool { db, schema })
}

/// The rest of a start once the modules are known: logic compiled, the state, the job worker, and
/// `listener` (bound here when `None`).
async fn run(
    config: Config,
    control: Control,
    pool: CheckedPool,
    installed: startup::Installed,
    listener: Option<listener::Listener>,
    token: Option<metrics::Token>,
    key: Option<zn_secret::MasterKey>,
) -> Result<Ready, StartError> {
    let CheckedPool { db, schema } = pool;
    let (registry, runtime) =
        compile_logic(config.logic, installed.registry, installed.bundles).await?;
    let state = AppState::with_logic(
        db.clone(),
        control,
        registry,
        config.tenant_cache,
        runtime,
        installed.holds,
    );
    // Before anything reads it: the defaults would be fixed by the first request otherwise.
    state.set_reads(config.reads);
    state.set_idempotency(config.idempotency);
    state.set_audit_body(config.audit.body);
    state.set_writes(writes::Writes::new(config.writes));
    state.set_cascade_inline(config.cascade_inline);
    state.set_recompute_page(config.recompute_page);
    state.set_relied_give_up(config.jobs_relied_give_up);
    state.set_cascade_live_jobs(config.cascade_live_jobs);
    state.set_cascade_revivals(config.cascade_revivals);
    state.set_bulk_pace(config.bulk_pace);
    state.set_cascade_schema(schema);
    state.set_in_flight(
        inflight::InFlight::new(config.listeners.in_flight()).map_err(|e| {
            StartError::Config(config::ConfigError {
                var: "ZN_IN_FLIGHT_PER_TENANT",
                reason: e.to_string(),
            })
        })?,
    );
    state.set_trusted_proxies(config.trusted_proxies.clone());
    // The one outbound client, before anything that could call out: its limits checked with the
    // rest of the settings, so only its TLS setup (`ZN-G820`) can refuse here.
    state.set_egress(
        zn_egress::Egress::with_settings(config.egress.clone()).map_err(StartError::Egress)?,
    );
    // The filestore, before the listener: its directories made and checked (`ZN-F245`).
    if let Some(files) = zn_files::Files::open(config.files.clone()).map_err(files_refused)? {
        state.set_files(files);
    }
    state.tenants().set_unknown_hosts(config.unknown_hosts);
    state.tenants().set_bounds(config.host_bounds);
    state.ready().set_every(config.ready_cache);
    state.ready().set_deadline(config.ready_ping);
    // Before the job worker and the listener: no channel admits a tenant on an unknown view.
    suspended::start(&state, config.suspended_read)
        .await
        .map_err(StartError::Suspended)?;
    // Before the listener: a keyset page trusts the relaxed columns only once they were read; a
    // start that cannot read them serves with no view, every page failing closed (`ZN-H538`).
    if let Err(e) = relaxed::start(&state, &config.relax_reading()).await {
        tracing::warn!(
            code = error::code::RELAXED_UNREAD,
            error = %e,
            "relaxed columns not read at start; keyset pages fail closed until a refresh reads them"
        );
    }
    // The host change log's mark first, so a change committed while the cache warms is read by the
    // first refresh.
    tenant::changes::start(&state, config.tenant_refresh).await;
    // The master key (loaded first thing) checked against the stored check value: another
    // version's check refuses the start (`ZN-G862`), a wrong key refuses every secret use
    // (`ZN-G846`), no key file leaves secrets off (`ZN-G840`).
    let keys = zn_secret::Keys::checked(key, state.control())
        .await
        .map_err(StartError::Secret)?;
    state.set_keys(keys);
    // Before the listener: a restart under a flood of unknown hosts still serves every tenant.
    let warm_started = std::time::Instant::now();
    tenant::warm(&state, config.tenant_cache_warm).await;
    // The time zone table too, in what is left of the same bound (one deadline for both), so the
    // first signed-in requests do not wait for it; a stop or a failure leaves it to the first
    // lookup.
    let left = config
        .tenant_cache_warm
        .saturating_sub(warm_started.elapsed());
    if left.is_zero() {
        tracing::info!("time zone table not read at start (ZN_TENANT_CACHE_WARM_MS spent or 0)");
    } else {
        let warmed = tokio::time::timeout(left, state.zones().warm(state.db())).await;
        match warmed {
            Ok(Ok(names)) => tracing::info!(names, "time zone table read"),
            Ok(Err(e)) => tracing::warn!(
                code = e.code(),
                "reading the time zone table at start failed: the first lookup reads it"
            ),
            Err(_) => tracing::warn!(
                "reading the time zone table stopped at ZN_TENANT_CACHE_WARM_MS: the first lookup reads it"
            ),
        }
    }
    let auth_config = config.auth.clone();
    // The breached list's body check gets what the host warm-up and the time zone table left of
    // the same bound (docs/decisions.md 7.9 "A file is verified once per identity").
    let warm_until = warm_started + config.tenant_cache_warm;
    // Built before the listener binds, so a worker that cannot start (`ZN-H440`) refuses to serve.
    let worker = if config.jobs {
        Some(job_worker(&config, &state, auth_config.clone()).await?)
    } else {
        tracing::info!("ZN_JOBS=off: this process runs no jobs");
        None
    };
    // The principal reader holds the state and the state holds the password setter (the auth
    // service holding the reader): a cycle that lives exactly as long as the process.
    if let Some(source) = principal::Principals::new(state.clone()) {
        let auth = Auth::new(db, source, auth_config);
        ready(config, state, auth, worker, token, listener, warm_until).await
    } else {
        tracing::warn!("no installed module declares a principal: nobody can sign in");
        let auth = Auth::new(db, NoUsers, auth_config);
        ready(config, state, auth, worker, token, listener, warm_until).await
    }
}

/// The job worker on its own pool of the application role (`ZN_JOBS_WRITERS`, the job bounds),
/// checked like the request pool, so jobs never take the connections of requests and sign-ins.
async fn job_worker(
    config: &Config,
    state: &AppState,
    auth: AuthConfig,
) -> Result<zn_jobs::Worker, StartError> {
    let pool = config.job_pool();
    let db = Db::connect(&pool).await.map_err(StartError::Db)?;
    startup::check_pool(&db, &config.app_role).await?;
    // One job per writer across tenants, a tenant at most its share of them (at most the pool's
    // share per tenant, so a leased job never waits for a connection behind its own tenant).
    let pacing = zn_jobs::Config {
        per_tenant: Some(config.jobs_per_tenant),
        grace: config.jobs_grace,
        spread: config.jobs_spread,
        due_scan_max: config.jobs_due_scan_max,
        due_page: config.jobs_due_page,
        visit: config.jobs_visit,
        effects: config.jobs_effects,
        effects_per_tenant: Some(config.jobs_effects_per_tenant),
        metric_kinds: config.jobs_metrics.kinds,
        bury_page: config.jobs_bury_page,
        sweep: config.jobs_sweep,
        unhandled_grace: config.jobs_unhandled_grace,
        barren_max: config.jobs_barren_max,
        relist_max: config.jobs_relist_max,
        ..zn_jobs::Config::default()
    };
    jobs::worker(state, db, auth, pacing)
}

/// Compiles every installed module's logic once, off the async reactor.
async fn compile_logic(
    pool: zn_runtime::PoolConfig,
    registry: Registry,
    bundles: std::collections::HashMap<String, String>,
) -> Result<(Registry, std::sync::Arc<zn_logic::Runtime>), StartError> {
    tokio::task::spawn_blocking(move || {
        zn_logic::Runtime::new(pool, &registry, &bundles)
            .map(|r| (registry, std::sync::Arc::new(r)))
            .map_err(|e| StartError::Logic(e.to_string()))
    })
    .await
    .map_err(|e| StartError::Logic(zn_sql::task::stopped(&e).to_owned()))?
}

/// A start that is done: both listeners bound, and nothing left that can fail. The tasks that run
/// beside serving start in [`Ready::serve`], so a start stopped before it leaves none of them behind.
struct Ready {
    config: Config,
    state: AppState,
    router: Router,
    listener: listener::Listener,
    /// The operator listener (`ZN_METRICS_ADDR`), its address and what it serves.
    operator: Option<(SocketAddr, listener::Listener, metrics::Metrics)>,
    worker: Option<zn_jobs::Worker>,
    unparker: Option<zn_jobs::Unparker>,
}

/// The last steps of a start: `state` behind `auth` on `bound` (the API listener a start waiting for
/// `zn migrate` already bound, else bound here), with `worker` to run beside it, and the operator
/// listener when `ZN_METRICS_ADDR` is set, behind `token`. The breached list's body is checked first,
/// until `warm_until` at most.
async fn ready<S: PrincipalSource>(
    config: Config,
    state: AppState,
    auth: Result<Auth<S>, AuthError>,
    worker: Option<zn_jobs::Worker>,
    token: Option<metrics::Token>,
    bound: Option<listener::Listener>,
    warm_until: std::time::Instant,
) -> Result<Ready, StartError> {
    let auth = auth.map_err(StartError::Auth)?;
    // The unpark side of parked jobs (#753), checked before anything is served.
    let unparker = jobs::unparker(worker.as_ref(), config.jobs_unpark)?;
    breached_list(&auth, warm_until).await;
    state.set_passwords(std::sync::Arc::new(auth.clone()));
    let router = app_with(
        state.clone(),
        config.request_timeout,
        config.body_limit,
        config.observe.settings(),
        with_auth(&auth),
    );
    let listener = match bound {
        Some(listener) => listener,
        None => bind(config.listen, config.listeners.api(), "")
            .await
            .map_err(StartError::Serve)?,
    };
    let operator = match config.observe.metrics {
        Some(addr) => {
            let bound = bind(addr, config.listeners.operator(), "ZN_METRICS_ADDR ")
                .await
                .map_err(StartError::Serve)?;
            let mut sources = metrics::sources(&state, worker.as_ref());
            sources.push(Box::new(metrics::Signin(auth.clone())));
            sources.push(Box::new(metrics::Sockets {
                listener: "api",
                connections: listener.connections(),
            }));
            sources.push(Box::new(metrics::Sockets {
                listener: "operator",
                connections: bound.connections(),
            }));
            let metrics = metrics::Metrics::new(sources, token, config.observe.metrics_limits);
            Some((addr, bound, metrics))
        }
        None => None,
    };
    Ok(Ready {
        config,
        state,
        router,
        listener,
        operator,
        worker,
        unparker,
    })
}

impl Ready {
    /// Serves until `stop` has a signal, the job worker and the operator listener beside the API,
    /// then lets the requests in flight and the running jobs finish within their graces; when the
    /// signal was seen.
    async fn serve(self, mut stop: Stop) -> std::time::Instant {
        let Self {
            config,
            state,
            router,
            listener,
            operator,
            worker,
            unparker,
        } = self;
        tracing::info!(listen = %config.listen, "serving");
        let operator = operator.map(|(addr, bound, metrics)| serve_operator(addr, bound, metrics));
        // Started only once nothing can fail before serving, so every exit below aborts it.
        let watch = startup::watch_sessions(state.clone(), startup::SESSION_PROBE_EVERY);
        // The held tenants read again while serving, so the job worker and every request see a hold
        // made or removed by an install run in another process (rule 19).
        let holds = holds::watch(state.clone(), config.holds_refresh);
        // The host change log read while serving, so a tenant suspended or made active again, or a host
        // removed, in another process reaches every request without waiting for the cache's TTL.
        let hosts = tenant::changes::watch(state.clone(), config.tenant_refresh);
        // The suspended tenants read again while serving, so every channel's admission check refuses a
        // tenant suspended in another process, and admits one made active again, within one refresh.
        let suspensions = suspended::watch(
            state.clone(),
            config.suspended_refresh,
            config.suspended_read,
        );
        // The relaxed columns read again while serving, so a column an install run makes nullable is
        // read before its constraint goes (docs/decisions.md section 3).
        let relaxing = relaxed::watch(state.clone(), config.relax_reading());
        // The partition headroom, only when a framework table is partitioned (docs/decisions.md 7.7).
        let headroom = (!zn_sql::partition::TABLES.is_empty()).then(|| {
            partitions::watch(
                state.clone(),
                zn_sql::partition::TABLES,
                config.partition_check.get(),
            )
        });
        // One shutdown for both: the signal ends serving and the worker; a caller that drops this
        // future ends the worker too, since the sender goes with the shutdown future.
        let (stop_worker, stopping) = tokio::sync::watch::channel(false);
        // The queue depth for the metrics, read on its own timer, never by a scrape or a request; each
        // read stops at the point statement timeout plus a second (the connection wait included).
        let m = config.jobs_metrics;
        let deadline = config.point_statement + std::time::Duration::from_secs(1);
        let depth = worker
            .as_ref()
            .map(|w| jobs::watch_depth(w.clone(), m.depth_every, m.depth_cap, deadline));
        let files = state.files_arc();
        // A suspended tenant's parked jobs made due again after each read of the suspended tenants.
        let unparking =
            unparker.map(|u| jobs::unpark(jobs::Unparking::new(u, &state), state.clone()));
        let worker = worker.map(|w| jobs::spawn(w, state, stopping));
        let signalled = listener
            .serve(router, async move {
                let signalled = stop.recv().await;
                tracing::info!("shutting down: finishing requests in flight");
                stop_worker.send_replace(true);
                signalled
            })
            .await;
        watch.abort();
        holds.abort();
        suspensions.abort();
        relaxing.abort();
        if let Some(hosts) = hosts {
            hosts.abort();
        }
        if let Some(headroom) = headroom {
            headroom.abort();
        }
        for task in [depth, unparking].into_iter().flatten() {
            task.abort();
        }
        if let Some(operator) = operator {
            operator.abort();
        }
        if let Some(worker) = worker
            && let Err(e) = worker.await
        {
            tracing::error!(
                error = zn_sql::task::stopped(&e),
                "the job worker ended abnormally"
            );
        }
        // Last, once neither a request nor a job in its grace can hold a spooled file.
        if let Some(files) = files {
            files.close();
        }
        signalled
    }
}

/// The production `protect` hook for [`app`]: session authentication on every record route, and the
/// sign-in routes (`POST /login`, `POST /logout`, `GET /me`) under `/auth`.
pub fn with_auth<S: PrincipalSource>(auth: &Auth<S>) -> impl FnOnce(Router) -> Router + use<S> {
    let auth = auth.clone();
    move |records| auth.protect(records).nest("/auth", auth.routes())
}

/// Puts the client address into the request as a [`ClientIp`]: the socket's, or behind a trusted
/// proxy the client its `X-Forwarded-For` names ([`proxy`], `ZN_TRUSTED_PROXIES`).
async fn client_ip(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    if let Some(ConnectInfo(addr)) = req.extensions().get::<ConnectInfo<SocketAddr>>().copied() {
        let (ip, source) = state.trusted_proxies().client(addr.ip(), req.headers());
        state.proxy_counts().count(source);
        req.extensions_mut().insert(ClientIp(ip));
    }
    next.run(req).await
}

/// Runs a request in a span naming its route (the path as declared, `/models/{model}/search`, never
/// the record ids or the tenant), so what is logged while it runs carries it.
async fn route_span(req: Request, next: Next) -> Response {
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map_or_else(String::new, |p| p.as_str().to_owned());
    let span = tracing::info_span!("request", route = %route);
    next.run(req).instrument(span).await
}

/// The [`PrincipalSource`] of the plain binary until module `base` (users and roles) provides the
/// real one: it knows no user, so every sign-in is refused like a wrong password.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoUsers;

impl PrincipalSource for NoUsers {
    type Grants = ();

    fn grants(&self, _: &Principal) -> Self::Grants {}

    fn load(
        &self,
        _db: &Db,
        _tenant: TenantId,
        _user: i64,
    ) -> impl Future<Output = Result<Option<Principal>, DbError>> + Send {
        std::future::ready(Ok(None))
    }
}

/// Serves `metrics` on the operator `listener` (bound on `addr`) until aborted; aborting it asks its
/// connections to close.
fn serve_operator(
    addr: SocketAddr,
    listener: listener::Listener,
    metrics: metrics::Metrics,
) -> tokio::task::JoinHandle<()> {
    tracing::info!(metrics = %addr, "serving metrics");
    let router = metrics::router(std::sync::Arc::new(metrics));
    tokio::spawn(listener.serve(router, std::future::pending()))
}

/// Binds `addr` within `limits`; an error names the address after `var` (`ZN-H433`).
async fn bind(
    addr: SocketAddr,
    limits: listener::Limits,
    var: &str,
) -> Result<listener::Listener, String> {
    let tcp = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("{var}{addr}: {e}"))?;
    listener::Listener::new(tcp, limits).map_err(|e| format!("{var}{addr}: {e}"))
}

/// What a role holds outside its own set, as the start's refusals say it: `a right on view v`, or
/// `a membership of r` for the own set checks' `membership of r` (R-rights3).
pub(crate) fn held(object: &str) -> String {
    object.strip_prefix("membership of ").map_or_else(
        || format!("a right on {object}"),
        |role| format!("a membership of {role}"),
    )
}

/// The text of `ZN-H434` ([`StartError::Exposed`]): the application role `role` holds `object`
/// outside its own set, which the text spells out from the one lists (R-rights3).
fn exposed(role: &str, object: &str) -> String {
    format!(
        "ZN-H434: the application role {role:?}, a role it is a member of, or PUBLIC holds {}, \
         outside its own set (the tables under the tenant policy with row-level security forced \
         and no other policy for it, rule or trigger, the sequences they own, and the functions {} \
         or, while a newer release migrated, any carrying the mark {:?}; never an object it owns, a \
         control relation ({} or a table carrying the mark {:?}), a parameter right, a foreign \
         server or wrapper, or a membership); a view or function over another table reads past \
         row-level security, so revoke it from each of them",
        held(object),
        zn_sql::control::functions(zn_sql::append_only::Holder::App).join(", "),
        zn_sql::control::FUNCTION_MARK,
        zn_sql::control::CONTROL_RELATIONS.join(", "),
        zn_sql::control::CONTROL_MARK,
    )
}

// ── The breached-password list at start | decisions 7.9 ──

/// Verifies the breached list's body before the listener binds, for at most what is left until
/// `until`; past it the check goes on in the background. A body that fails does not refuse the
/// start: password sets answer `503 ZN-A622` until a good file is renamed in, and sign-in leaves its
/// mark off. The header was checked by `Auth::new` (a failure there refused the start).
async fn breached_list<S: PrincipalSource>(auth: &Auth<S>, until: std::time::Instant) {
    if auth.config().breached == zn_auth::BreachedFile::Off {
        tracing::warn!(
            "ZN_BREACHED_FILE=off: new passwords are not checked against a breached password list"
        );
        return;
    }
    let left = until.saturating_duration_since(std::time::Instant::now());
    match auth.verify_breached(left).await {
        Ok(true) => tracing::info!(
            age_seconds = auth.breached_stats().age_seconds,
            "breached password list verified"
        ),
        Ok(false) => tracing::warn!(
            code = "ZN-A622",
            "the breached password list's body check goes on past ZN_TENANT_CACHE_WARM_MS: \
             password sets answer ZN-A622 until it passes"
        ),
        Err(e) => tracing::warn!(
            code = e.code(),
            error = %e,
            "the breached password list failed its body check: password sets answer ZN-A622 \
             until a good file is renamed in"
        ),
    }
}

/// A filestore that cannot open refuses the start (`ZN-H430` naming the setting, with `ZN-F245`).
fn files_refused(e: zn_files::FilesError) -> StartError {
    let (var, reason) = match e {
        zn_files::FilesError::Setting { var, reason } => (var, reason),
        other => ("ZN_FILES_STORE", other.to_string()),
    };
    StartError::Config(config::ConfigError {
        var,
        reason: format!("ZN-F245: {reason}"),
    })
}

/// Sets this process's limits from `config` before anything compiles or enqueues: the compile
/// limits (`ZN_LOGIC_COMPILE_MS`, `ZN_LOGIC_COMPILE_SLOTS`, `ZN_LOGIC_COMPILE_BYTES`) and the job
/// payload limit (`ZN_JOBS_PAYLOAD_BYTES`). The start and every `zn` command that reads the
/// server's settings call it; `zn test`, which reads no other server setting, calls
/// [`compile_limits_from`].
///
/// # Errors
/// `ZN-H437` when other compile limits are already in force in this process; the jobs error
/// (`ZN-J731`) when another payload limit is.
pub fn process_limits(config: &Config) -> Result<(), StartError> {
    zn_runtime::QuickJs::configure_compile(config.compile)
        .map_err(|e| StartError::Logic(e.to_string()))?;
    zn_jobs::set_payload_limit(config.jobs_payload_bytes)
        .map_err(|e| StartError::Jobs(e.to_string()))
}

/// The compile part of [`process_limits`], from the three compile settings alone, read through
/// `get`, for a command that needs no other server setting (`zn test`).
///
/// # Errors
/// `ZN-H430` for a setting out of its range, `ZN-H437` when other limits are already in force.
pub fn compile_limits_from(get: &impl Fn(&str) -> Option<String>) -> Result<(), StartError> {
    let limits = config::compile_settings(get).map_err(StartError::Config)?;
    zn_runtime::QuickJs::configure_compile(limits).map_err(|e| StartError::Logic(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exposed_role_names_the_object_and_its_own_set_from_the_one_lists() {
        let text = StartError::Exposed {
            role: "zn_app".to_owned(),
            object: "view zn_tenant_all".to_owned(),
        }
        .to_string();
        assert!(
            text.starts_with(
                "ZN-H434: the application role \"zn_app\", a role it is a member of, or PUBLIC \
                 holds a right on view zn_tenant_all, outside its own set"
            ),
            "{text}"
        );
        assert!(text.ends_with("so revoke it from each of them"), "{text}");
        assert!(
            text.contains(zn_sql::control::FUNCTION_MARK)
                && text.contains(zn_sql::control::CONTROL_MARK),
            "{text}"
        );
        assert_eq!(
            held("membership of pg_signal_backend"),
            "a membership of pg_signal_backend"
        );
        assert_eq!(held("large object 7"), "a right on large object 7");
        for relation in zn_sql::control::CONTROL_RELATIONS {
            assert!(text.contains(relation), "{relation}: {text}");
        }
        for function in zn_sql::control::functions(zn_sql::append_only::Holder::App) {
            assert!(text.contains(&function), "{function}: {text}");
        }
    }

    /// An egress client that cannot start carries egress's own code (#943).
    #[test]
    fn an_egress_client_that_cannot_start_keeps_its_code() {
        let e = StartError::Egress(zn_egress::EgressError::TlsSetup("no roots".to_owned()));
        let text = e.to_string();
        assert!(text.starts_with("ZN-G820: "), "{text}");
        assert!(text.contains("no roots"), "{text}");
    }
}

// ── The checked request pool (#833 step 5b) ──

/// The request pool [`checked_pool`] checked, and the schema its across role check read (where the
/// planner creates module tables; a delete job's edge gate names it).
#[derive(Clone)]
pub struct CheckedPool {
    pub db: Db,
    pub schema: String,
}

// ── the start refused for held tenants ──

/// `ZN-H439`'s text: every tenant (`tenants`) is held, with the codes that held them.
fn all_held(tenants: usize, codes: &[String]) -> String {
    let codes = if codes.is_empty() {
        String::new()
    } else {
        format!(" ({})", codes.join(", "))
    };
    format!(
        "ZN-H439: every tenant ({tenants}) is held: the shipped data of this release does not load \
         for any of them{codes}; fix the release's data or roll back"
    )
}
