//! The module install and upgrade executor (`docs/decisions.md` sections 2.2, 5 and 7.1).
//!
//! Given the built modules on the module path ([`source::load_path`]) and the tenants of a database,
//! [`Executor::run`]:
//!
//! 1. checks every logic bundle before anything is applied: its SHA-256 against `logic.sha256`, a
//!    trial load in `zn-runtime`, its exports against `logic.exports` ([`bundle`]);
//! 2. checks that the target manifests load (`zn check` errors refuse the run);
//! 3. under the migration advisory lock on the owner connection, plans the schema from the installed
//!    release to the target once for the database (tables are shared by every tenant), refuses a dev
//!    build on a database not flagged `dev` and a plan above the allowed risk without its approval,
//!    applies the expand steps op by op (resumable, retried while tables are busy) and records the
//!    release ([`apply`], [`release`]);
//! 4. per tenant, as the application role: role records, shipped data (`data/`, and `demo/` with
//!    [`Options::demo`]; [`shipped`]), recomputes of stored computes whose logic or definition changed
//!    (through [`zn_logic::Plan`] and the [`zn_logic::Runtime`] holder), and the tenant's `zn_module`
//!    records ([`tenant`]). Each of these transactions is tried again after a lost deadlock or a busy
//!    lock. A tenant whose shipped data fails (`ZN-M089`, `ZN-M090`) is held ([`hold`]) and the run
//!    carries on with the others; a later run that moves it to the target releases it.
//!
//! Every step is safe to run again: a run that stopped part way resumes where it stopped.
#![forbid(unsafe_code)]

pub mod apply;
pub mod bundle;
pub mod error;
pub mod hold;
pub mod pages;
pub mod recompute;
pub mod record;
pub mod release;
mod retrying;
pub mod roles;
pub mod schema;
pub mod shipped;
pub mod source;
pub mod tenant;

use std::collections::HashMap;
use std::sync::Arc;

use zn_engine::manifest::Manifest;
use zn_engine::registry::Registry;
use zn_logic::{Plan, Runtime};
use zn_runtime::PoolConfig;
use zn_schema::Risk;
use zn_sql::Db;
use zn_sql::control::{DEV, Migrator};
use zn_sql::ddl::AppRole;
use zn_sql::query::TenantId;

pub use apply::{Retry, plan_sha256};
pub use error::InstallError;
pub use hold::{Hold, held};
pub use pages::{PageLock, PageRows};
pub use recompute::Paging;
pub use release::State;
pub use schema::framework_migrations;
pub use source::{Module, load_module, load_path};
pub use tenant::TenantReport;

/// `lock_timeout` of every DDL statement (`zn_schema::LOCK_TIMEOUT_MS`).
pub const LOCK_TIMEOUT_MS: u32 = zn_schema::LOCK_TIMEOUT_MS;

/// How a run may proceed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// The highest plan risk applied without approval. R1 by default: the planner only ever emits R0
    /// (metadata) and R1 (scans and index builds); data changes and drops need a human.
    pub allowed: Risk,
    /// The SHA-256 of a plan a human approved ([`plan_sha256`]); lets exactly that plan above
    /// `allowed` through.
    pub approved: Option<String>,
    /// Run the contract steps right after the expand steps, for when no older release is running
    /// (a single process, or `zn migrate --contract`). Otherwise they run at the next upgrade.
    pub contract: bool,
    /// Accept a target that drops installed modules or lowers their version: an explicit decision
    /// (`zn migrate --downgrade`), never at startup. Without it such a target is refused (`ZN-M084`,
    /// `ZN-M085`), except one that only lowers versions, which is an older release starting during a
    /// rolling deploy: it plans and applies nothing.
    pub downgrade: bool,
    /// Rows per recompute page ([`PageRows`]: `ZN_INSTALL_PAGE_ROWS`, `zn migrate --page-rows`).
    pub page_rows: PageRows,
    /// How long a recompute page waits for a row another transaction holds ([`PageLock`]:
    /// `ZN_INSTALL_PAGE_LOCK_MS`); a page that gave up is tried again under `retry`, stretched so the
    /// page keeps the patience it had with the install pool's 5 s lock wait
    /// (docs/decisions.md section 5 "Recompute pages").
    pub page_lock: PageLock,
    /// For tests only, not a tuning knob: the most rows one statement of a recompute page's write
    /// sends; `None` (the default, and the only value outside tests) sends as many as the
    /// protocol's bind parameters allow, which is also the ceiling of a smaller value. It lets the
    /// integration tests force a split write on a few rows; public because those tests are another
    /// crate, hidden from the documentation.
    #[doc(hidden)]
    pub page_write_rows: Option<std::num::NonZeroUsize>,
    pub retry: Retry,
    /// Load each module's `demo/` records as well as its `data/` ones (`--demo`). Demo records once
    /// loaded stay; a run without the flag neither updates nor retires them.
    pub demo: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            allowed: Risk::R1,
            approved: None,
            contract: false,
            downgrade: false,
            page_rows: PageRows::DEFAULT,
            page_lock: PageLock::DEFAULT,
            page_write_rows: None,
            retry: Retry::DEFAULT,
            demo: false,
        }
    }
}

/// What a run did.
#[derive(Debug, Clone)]
pub struct Outcome {
    /// The installed state now: the schema release.
    pub state: State,
    /// Whether the database is flagged `dev`.
    pub dev: bool,
    /// The plan this run applied (empty when the target was installed already).
    pub plan: zn_schema::Plan,
    pub plan_sha256: String,
    /// The release this run recorded, and the one whose contract steps it ran.
    pub release: Option<i64>,
    pub contracted: Option<i64>,
    /// DDL ops that ran (ops already in place are skipped).
    pub ran: usize,
    /// The target is an older release than the one installed, or the settled release while a newer
    /// one stopped part way: nothing was planned or applied and no tenant was touched; it serves
    /// against the installed schema.
    pub older: bool,
    pub tenants: Vec<TenantReport>,
    /// The tenants this run held: their shipped data failed, so they stay where they were.
    pub held: Vec<Hold>,
    /// The registry of the target, resolved through the installed catalog.
    pub registry: Registry,
}

/// Applies module installs and upgrades: DDL on the owner connection, data as the application role.
pub struct Executor {
    owner_url: String,
    app_role: AppRole,
    db: Db,
}

impl Executor {
    /// `owner_url` connects as the owner of the module tables (it runs DDL only); `db` is the request
    /// pool's role, `app_role`, which row-level security filters.
    #[must_use]
    pub fn new(owner_url: impl Into<String>, app_role: AppRole, db: Db) -> Self {
        Self {
            owner_url: owner_url.into(),
            app_role,
            db,
        }
    }

    async fn migrator(&self) -> Result<Migrator, InstallError> {
        Migrator::connect(&self.owner_url, LOCK_TIMEOUT_MS)
            .await
            .map_err(InstallError::db("connecting as the owner"))
    }

    /// Installs or upgrades `modules` (every module of the installation) and moves each of `tenants`
    /// to them.
    ///
    /// # Errors
    /// [`InstallError`]; nothing is applied when a check before the schema fails, and a run that
    /// stopped part way is resumed by running it again.
    pub async fn run(
        &self,
        modules: &[Module],
        tenants: &[TenantId],
        options: &Options,
    ) -> Result<Outcome, InstallError> {
        let mut bundles = HashMap::new();
        for module in modules {
            if bundle::check(module)?.is_some()
                && let Some(text) = &module.bundle
            {
                bundles.insert(module.name().to_owned(), text.clone());
            }
        }
        let mut raw = Vec::new();
        for module in modules {
            raw.extend(shipped::read(module)?);
        }
        let target: Vec<Manifest> = modules.iter().map(|m| m.manifest.clone()).collect();
        let retired = source::retired(modules);
        self.check_data_role().await?;
        let m = self.migrator().await?;
        m.lock()
            .await
            .map_err(InstallError::db("taking the migration lock"))?;
        let input = Input {
            target: &target,
            retired: &retired,
            bundles: &bundles,
            shipped: &raw,
        };
        let result = self.locked(&m, &input, tenants, options).await;
        // Ending the connection releases the lock as well; unlocking first lets a waiter go sooner.
        let unlocked = m.unlock().await;
        let outcome = result?;
        unlocked.map_err(InstallError::db("releasing the migration lock"))?;
        Ok(outcome)
    }

    async fn locked(
        &self,
        m: &Migrator,
        input: &Input<'_>,
        tenants: &[TenantId],
        options: &Options,
    ) -> Result<Outcome, InstallError> {
        let (target, retired) = (input.target, input.retired);
        let installed = apply::releases(m).await?.state;
        let before =
            Registry::load(target, &installed.catalog()?).map_err(InstallError::Manifests)?;
        // Shipped data is checked before anything is applied; demo files are checked even unloaded.
        let files: Vec<shipped::File> = shipped::check::check(input.shipped, &before)?
            .into_iter()
            .filter(|f| options.demo || f.kind == shipped::Kind::Data)
            .collect();
        let gate = apply::Gate {
            allowed: options.allowed,
            approved: options.approved.clone(),
            contract: options.contract,
            downgrade: options.downgrade,
            retry: options.retry,
            held: hold::held(&self.db, tenants)
                .await?
                .iter()
                .map(|h| h.tenant.0)
                .collect(),
        };
        let schema = apply::schema(m, target, retired, &self.app_role, &gate).await?;
        let registry =
            Registry::load(target, &schema.state.catalog()?).map_err(InstallError::Manifests)?;
        let mut reports = Vec::with_capacity(tenants.len());
        let mut held = Vec::new();
        let tenants = if schema.older { &[][..] } else { tenants };
        if !tenants.is_empty() {
            let plan = Plan::new(&registry);
            let runtime = Arc::new(runtime(&registry, input.bundles).await?);
            let context = tenant::Context {
                db: &self.db,
                registry: &registry,
                plan: &plan,
                runtime: &runtime,
                target,
                files: &files,
                demo: options.demo,
                rows: options.page_rows.get(),
                page_lock: options.page_lock.get(),
                write_rows: options.page_write_rows,
                retry: options.retry,
            };
            for &tenant in tenants {
                // Boxed: the data steps' future is large, and the executor's future stays small.
                match Box::pin(tenant::sync(&context, tenant)).await {
                    Ok(report) => {
                        let p = report.paging;
                        tracing::info!(
                            tenant = tenant.0,
                            recomputed = report.recomputed,
                            pages = p.pages,
                            longest_page_ms = p.longest_page.as_millis(),
                            longest_compute_ms = p.longest_compute.as_millis(),
                            lock_retries = p.lock_retries,
                            "tenant data steps done"
                        );
                        if hold::release(&self.db, tenant).await? {
                            tracing::info!(tenant = tenant.0, "tenant released");
                        }
                        reports.push(report);
                    }
                    Err(e) if hold::holds(&e) => {
                        tracing::error!(tenant = tenant.0, error = %e, "tenant held");
                        held.push(hold::hold(&self.db, tenant, &e).await?);
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(Outcome {
            state: schema.state,
            dev: schema.dev,
            plan: schema.plan,
            plan_sha256: schema.plan_sha256,
            release: schema.release,
            contracted: schema.contracted,
            ran: schema.ran,
            older: schema.older,
            tenants: reports,
            held,
            registry,
        })
    }

    /// The installed state (the newest schema release; empty on a fresh database) and whether the
    /// database is flagged `dev`.
    ///
    /// # Errors
    /// `ZN-M080`, `ZN-M079`.
    pub async fn installed(&self) -> Result<(State, bool), InstallError> {
        let m = self.migrator().await?;
        let state = apply::releases(&m).await?.state;
        let dev = m
            .has_flag(DEV)
            .await
            .map_err(InstallError::db("reading the dev flag"))?;
        Ok((state, dev))
    }

    /// Flags the database as a dev database, the only kind a dev build is applied to. An explicit
    /// owner action (the `zn` CLI, tests); never set from the environment.
    ///
    /// # Errors
    /// `ZN-M080`.
    pub async fn mark_dev(&self) -> Result<(), InstallError> {
        self.migrator()
            .await?
            .set_flag(DEV)
            .await
            .map_err(InstallError::db("setting the dev flag"))
    }

    /// Refuses a data connection row-level security would not filter: decisions 5 has backfills and
    /// data migrations run as a role without `BYPASSRLS`, so a tenant's data steps never reach another's.
    async fn check_data_role(&self) -> Result<(), InstallError> {
        let role = self
            .db
            .role()
            .await
            .map_err(InstallError::db("reading the data connection's role"))?;
        let expected = self.app_role.ident().as_str();
        let problem = if role.session != role.name {
            Some(format!(
                "it logs in as {:?} and switches to {:?}",
                role.session, role.name
            ))
        } else if role.name != expected {
            Some(format!(
                "it connects as {:?}, not the application role {expected:?}",
                role.name
            ))
        } else if role.superuser {
            Some(format!("{:?} is a superuser", role.name))
        } else if role.bypass_rls {
            Some(format!("{:?} has BYPASSRLS", role.name))
        } else {
            None
        };
        problem.map_or(Ok(()), |p| Err(InstallError::DataRole(p)))
    }
}

/// What a run installs, read and checked before the migration lock.
struct Input<'a> {
    target: &'a [Manifest],
    retired: &'a zn_schema::Retired,
    /// Each module's checked logic bundle text, by module name.
    bundles: &'a HashMap<String, String>,
    shipped: &'a [shipped::RawFile],
}

/// The logic runtime of the data steps: each bundle compiled once (off the async reactor) and loaded
/// per tenant on first use, the holder the server's write path uses too.
async fn runtime(
    registry: &Registry,
    bundles: &HashMap<String, String>,
) -> Result<Runtime, InstallError> {
    if bundles.is_empty() {
        return Ok(Runtime::empty());
    }
    let (registry, bundles) = (registry.clone(), bundles.clone());
    let built = tokio::task::spawn_blocking(move || {
        Runtime::new(PoolConfig::default(), &registry, &bundles)
    })
    .await
    .map_err(|e| InstallError::Record(format!("compiling the logic bundles: {e}")))?;
    Ok(built?)
}
