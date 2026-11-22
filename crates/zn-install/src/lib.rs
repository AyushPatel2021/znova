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
//! 4. per tenant, as the application role: role records, recomputes of stored computes whose logic or
//!    definition changed, and the tenant's `zn_module` records ([`tenant`]).
//!
//! Every step is safe to run again: a run that stopped part way resumes where it stopped.
#![forbid(unsafe_code)]

pub mod apply;
pub mod bundle;
mod calendar;
pub mod error;
pub mod recompute;
pub mod record;
pub mod release;
pub mod roles;
pub mod schema;
pub mod source;
pub mod tenant;

use std::collections::HashMap;
use std::num::NonZeroU32;

use zn_engine::manifest::Manifest;
use zn_engine::registry::Registry;
use zn_schema::Risk;
use zn_sql::Db;
use zn_sql::control::{DEV, Migrator};
use zn_sql::ddl::AppRole;
use zn_sql::query::TenantId;

pub use apply::{Retry, plan_sha256};
pub use error::InstallError;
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
    /// Rows per recompute page.
    pub page_rows: NonZeroU32,
    pub retry: Retry,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            allowed: Risk::R1,
            approved: None,
            contract: false,
            downgrade: false,
            page_rows: NonZeroU32::MIN.saturating_add(499),
            retry: Retry::DEFAULT,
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
            if let Some(checked) = bundle::check(module)? {
                bundles.insert(checked.module.clone(), checked);
            }
        }
        let target: Vec<Manifest> = modules.iter().map(|m| m.manifest.clone()).collect();
        let retired = source::retired(modules);
        self.check_data_role().await?;
        let m = self.migrator().await?;
        m.lock()
            .await
            .map_err(InstallError::db("taking the migration lock"))?;
        let result = self
            .locked(&m, &target, &retired, &bundles, tenants, options)
            .await;
        // Ending the connection releases the lock as well; unlocking first lets a waiter go sooner.
        let unlocked = m.unlock().await;
        let outcome = result?;
        unlocked.map_err(InstallError::db("releasing the migration lock"))?;
        Ok(outcome)
    }

    async fn locked(
        &self,
        m: &Migrator,
        target: &[Manifest],
        retired: &zn_schema::Retired,
        bundles: &HashMap<String, bundle::Checked>,
        tenants: &[TenantId],
        options: &Options,
    ) -> Result<Outcome, InstallError> {
        let installed = apply::releases(m).await?.state;
        Registry::load(target, &installed.catalog()?).map_err(InstallError::Manifests)?;
        let gate = apply::Gate {
            allowed: options.allowed,
            approved: options.approved.clone(),
            contract: options.contract,
            downgrade: options.downgrade,
            retry: options.retry,
        };
        let schema = apply::schema(m, target, retired, &self.app_role, &gate).await?;
        let registry =
            Registry::load(target, &schema.state.catalog()?).map_err(InstallError::Manifests)?;
        let mut reports = Vec::with_capacity(tenants.len());
        let tenants = if schema.older { &[][..] } else { tenants };
        for &tenant in tenants {
            reports.push(
                tenant::sync(
                    &self.db,
                    tenant,
                    &registry,
                    target,
                    bundles,
                    options.page_rows,
                )
                .await?,
            );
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
