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
//!    lock. A recompute page whose compute call runs past the logic deadline or out of its memory
//!    limit is tried again at half its rows ([`recompute`]). A tenant whose shipped data fails
//!    (`ZN-M089`, `ZN-M090`), whose computed values the database refuses (`ZN-M160`), or whose
//!    recompute page of one row still runs past either limit (`ZN-M130`), is held ([`hold`]) and the run carries on with the others; a later run that
//!    moves it to the target releases it, and an operator may release the hold before that
//!    ([`Executor::release_hold`]) so a new target can reach it. A tenant whose
//!    last finished target has the run's key is skipped: found for every tenant in one statement, so
//!    a start with nothing to do costs one statement, not one walk per tenant ([`sync`]).
//!
//! Every step is safe to run again: a run that stopped part way resumes where it stopped.
#![forbid(unsafe_code)]

pub mod apply;
mod bridges;
pub mod bundle;
pub mod cascade;
pub mod error;
pub mod fit;
pub mod hold;
pub mod money;
pub mod newer;
pub mod pages;
pub mod recompute;
pub mod record;
pub mod release;
mod retrying;
pub mod roles;
pub mod schema;
pub mod shipped;
pub mod source;
mod stand;
mod steps;
pub mod sync;
pub mod tenant;

use std::collections::HashMap;
use std::sync::Arc;

use zn_engine::manifest::Manifest;
use zn_engine::registry::Registry;
use zn_logic::effects::Checked;
use zn_logic::{Plan, Runtime};
use zn_runtime::PoolConfig;
use zn_schema::Risk;
use zn_sql::Db;
use zn_sql::control::{ConcurrentLock, DEV, LockWait, Migrator};
use zn_sql::ddl::AppRole;
use zn_sql::query::TenantId;

#[cfg(feature = "test-clock")]
pub use apply::RelaxSleep;
pub use apply::{PendingContract, Retry, plan_sha256};
pub use cascade::{CascadeWait, CascadeWaits};
pub use error::{InstallError, RelaxCause};
pub use fit::{Behind, Fit, fit};
pub use hold::{Hold, Release, Released, held};
pub use newer::{Newer, NewerCause};
#[cfg(feature = "test-clock")]
pub use pages::PageClock;
pub use pages::{ComputeDeadline, PageBudget, PageLock, PageRows};
pub use recompute::Paging;
pub use release::State;
pub use schema::framework_migrations;
pub use source::{Module, load_module, load_path};
pub use stand::AsIs;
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
    /// `ZN-M085`), except the release directly before the installed one until its contract runs, an
    /// older release starting during a rolling deploy: with or without this it plans and applies
    /// nothing, since a downgrade would contract what that release needs (docs/decisions.md 5 "The
    /// release before serves until the contract").
    pub downgrade: bool,
    /// Rows per recompute page ([`PageRows`]: `ZN_INSTALL_PAGE_ROWS`, `zn migrate --page-rows`).
    pub page_rows: PageRows,
    /// How long a recompute page waits for a row another transaction holds ([`PageLock`]:
    /// `ZN_INSTALL_PAGE_LOCK_MS`); a page that gave up is tried again under `retry`, stretched so the
    /// page keeps the patience it had with the install pool's 5 s lock wait
    /// (docs/decisions.md section 5 "Recompute pages").
    pub page_lock: PageLock,
    /// How long one recompute page's compute call may run ([`ComputeDeadline`]:
    /// `ZN_INSTALL_COMPUTE_MS`, `zn migrate --compute-ms`); a page past it is halved and tried
    /// again, a page of one row past it holds its tenant (docs/decisions.md section 5 "Recompute
    /// pages").
    pub compute: ComputeDeadline,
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
    /// Which tenants the run moves ([`Tenants`]): the ones not already up to date, or every one
    /// (`zn migrate --all-tenants`).
    pub tenants: Tenants,
    /// How long a recompute page may hold its rows, from its locking read to its commit, before
    /// the next page is halved ([`PageBudget`]: `ZN_INSTALL_PAGE_BUDGET_MS`, `zn migrate
    /// --page-budget-ms`; docs/decisions.md section 5 "Recompute pages").
    pub page_budget: PageBudget,
    /// How long the run waits for the framework migration lock another process holds
    /// ([`LockWait`]: `ZN_MIGRATION_LOCK_WAIT_MS`, `zn migrate --lock-wait-ms`); past it the run
    /// stops with `ZN-S395` (docs/decisions.md section 5 "Never waiting without a timeout").
    pub lock_wait: LockWait,
    /// The request writers' lock wait (`ZN_DB_LOCK_TIMEOUT_MS`, 2 s by default), which a recompute
    /// page's statements stay under: each page of more than one row opens with a
    /// `statement_timeout` of the page lock wait plus the page budget, at most this less 1 ms
    /// (docs/decisions.md section 5 "Recompute pages", "Page budget").
    pub writers_lock: std::time::Duration,
    /// What times a page's hold against `page_budget` ([`PageClock::Wall`] by default): a test
    /// switch, only in builds with the feature `test-clock`, which only this crate's own tests
    /// enable.
    #[cfg(feature = "test-clock")]
    pub page_clock: PageClock,
    /// The logic input limit of the data steps' engine pool (`zn_runtime::Limits::input_bytes`)
    /// instead of the server's default, so the tests reach it with a few rows: a test switch, only
    /// in builds with the feature `test-clock`, like `page_clock`.
    #[cfg(feature = "test-clock")]
    pub page_input_bytes: Option<std::num::NonZeroUsize>,
    /// How many months after the current one get a partition of every partitioned framework
    /// table at each run ([`zn_sql::partition::Ahead`]: `ZN_PARTITIONS_AHEAD`; docs/decisions.md
    /// 7.7).
    pub partitions_ahead: zn_sql::partition::Ahead,
    /// The statement timeout of the partition step ([`zn_sql::partition::StatementLimit`]:
    /// `ZN_PARTITION_STATEMENT_MS`; docs/decisions.md 7.7).
    pub partition_statement: zn_sql::partition::StatementLimit,
    /// How long a DDL step that cannot run in a transaction (a concurrent index build or drop, a
    /// concurrent detach, its `FINALIZE`) waits for its locks instead of [`LOCK_TIMEOUT_MS`]
    /// ([`ConcurrentLock`]: `ZN_INSTALL_CONCURRENT_LOCK_MS`; docs/decisions.md section 5
    /// "Concurrent steps wait longer").
    pub concurrent_lock: ConcurrentLock,
    /// How long a run that makes columns nullable waits after recording them, before it drops
    /// their `NOT NULL` (`ZN_RELAX_WAIT_MS`, [`RELAX_WAIT`] by default; docs/decisions.md section 3
    /// "A field made optional during a rolling deploy"). Not waited under `contract`.
    pub relax_wait: std::time::Duration,
    /// What that wait sleeps on ([`RelaxSleep::Wall`] by default): a test switch, only in builds
    /// with the feature `test-clock`, like `page_clock`.
    #[cfg(feature = "test-clock")]
    pub relax_sleep: RelaxSleep,
    /// How long the run waits for delete jobs too big for one request before `ZN-M096`
    /// ([`CascadeWait`]: `ZN_INSTALL_CASCADE_WAIT_MS`, `zn migrate --cascade-wait-ms`;
    /// docs/decisions.md section 5 "The install waits for delete jobs").
    pub cascade_wait: CascadeWait,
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
            compute: ComputeDeadline::DEFAULT,
            page_write_rows: None,
            retry: Retry::DEFAULT,
            demo: false,
            tenants: Tenants::Stale,
            page_budget: PageBudget::DEFAULT,
            lock_wait: LockWait::DEFAULT,
            writers_lock: zn_sql::db::WRITE_LOCK,
            #[cfg(feature = "test-clock")]
            page_clock: PageClock::Wall,
            #[cfg(feature = "test-clock")]
            page_input_bytes: None,
            partitions_ahead: zn_sql::partition::Ahead::DEFAULT,
            partition_statement: zn_sql::partition::StatementLimit::DEFAULT,
            concurrent_lock: ConcurrentLock::DEFAULT,
            relax_wait: RELAX_WAIT,
            #[cfg(feature = "test-clock")]
            relax_sleep: RelaxSleep::Wall,
            cascade_wait: CascadeWait::DEFAULT,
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
    /// The target serves as it is: the release before the installed one (`one_behind`), the settled
    /// release while a newer one stopped part way, or the installed one on a newer database
    /// (`newer`): nothing was planned or applied and no tenant was touched; it serves against the
    /// installed schema.
    pub older: bool,
    /// The target is the release directly before the installed one, whose contract has not run.
    pub one_behind: bool,
    /// The framework migrations of the ledger this binary does not know, sorted: a newer zn migrated
    /// (docs/decisions.md 5 "An older binary on a newer database"). Empty without
    /// [`Executor::with_framework`].
    pub newer: Vec<String>,
    pub tenants: Vec<TenantReport>,
    /// The tenants this run held: their shipped data failed, or one of their rows alone ran a
    /// compute past the logic deadline, so they stay where they were; or their numbers repeat
    /// (`ZN-H819`), listed by each run that finds them still repeating (a tenant that keeps an
    /// earlier hold for another reason is not listed). Each tenant once.
    pub held: Vec<Hold>,
    /// Every hold among the run's tenants when it ended, in their order: the ones it held and the
    /// ones still held from before, so a caller need not read them again (a tenant already up to
    /// date is never held).
    pub holds: Vec<Hold>,
    /// The tenants already up to date ([`sync`]): their last finished target has this run's key, so
    /// the run did not move them.
    pub skipped: usize,
    /// The registry of the target, resolved through the installed catalog.
    pub registry: Registry,
    /// What the run's partition step did: pending detaches finished, partitions and indexes made,
    /// and the steps that failed without failing the run (docs/decisions.md 7.7 "As built").
    pub partitions: zn_sql::control::migrator::Report,
    /// What the run's waits for delete jobs cost, both halves (docs/decisions.md 5 "The install
    /// waits for delete jobs").
    pub cascade: CascadeWaits,
    /// The bridges of the target that wait, each with the modules it waits for and what the database
    /// keeps of it (docs/decisions.md 5 "A held bridge").
    pub waiting: Vec<zn_schema::Held>,
}

/// Applies module installs and upgrades: DDL on the owner connection, data as the application role.
pub struct Executor {
    owner_url: String,
    app_role: AppRole,
    db: Db,
    /// The partitioned framework tables each run makes partitions for.
    partitioned: &'static [zn_sql::partition::Table],
    /// `ZN_AUDIT_BODY_BYTES`: the largest audit record the executor writes (a hold release, a
    /// module's `module.install`).
    audit_body: zn_sql::audit::BodyLimit,
    /// The framework migrations this binary knows ([`Executor::with_framework`]).
    framework: Option<Vec<String>>,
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
            partitioned: zn_sql::partition::TABLES,
            audit_body: zn_sql::audit::BodyLimit::DEFAULT,
            framework: None,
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
        // Compiling and trial-loading the bundles runs their code: on a blocking thread, off the
        // async one.
        let all = modules.to_vec();
        let bundles = tokio::task::spawn_blocking(move || check_bundles(&all))
            .await
            .map_err(|e| {
                InstallError::Record(format!(
                    "checking the logic bundles: {}",
                    zn_sql::task::stopped(&e)
                ))
            })??;
        let mut raw = Vec::new();
        for module in modules {
            raw.extend(shipped::read(module)?);
        }
        let target: Vec<Manifest> = modules.iter().map(|m| m.manifest.clone()).collect();
        recordable(&target)?;
        let key = sync::key(&sync::code(), &target, &raw, options.demo)?;
        let retired = source::retired(modules);
        self.check_data_role().await?;
        let m = self
            .migrator()
            .await?
            .with_lock_wait(options.lock_wait)
            .with_concurrent_lock(options.concurrent_lock);
        m.lock()
            .await
            .map_err(InstallError::db("taking the migration lock"))?;
        let input = Input {
            target: &target,
            retired: &retired,
            bundles: &bundles,
            shipped: &raw,
            key: &key,
        };
        // Boxed: the schema and data steps' future is large; a caller's future stays small.
        let result = Box::pin(self.locked(&m, &input, tenants, options)).await;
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
        let target = input.target;
        let FirstRead {
            installed,
            due,
            unbuilt,
            newer,
        } = self.first_read(m, options).await?;
        if options.contract && !newer.is_empty() {
            // Whatever the target: a contract drops what this planner may not know (#986).
            return Err(InstallError::NewerFramework(Newer {
                ids: newer,
                cause: NewerCause::Contract,
            }));
        }
        let before =
            Registry::load(target, &installed.catalog()?).map_err(InstallError::Manifests)?;
        // Shipped data is checked before anything is applied; demo files are checked even unloaded.
        let files: Vec<shipped::File> = shipped::check::check(input.shipped, &before)?
            .into_iter()
            .filter(|f| options.demo || f.kind == shipped::Kind::Data)
            .collect();
        let (stale, skipped) = Self::stale(m, input, tenants, options).await?;
        // A tenant the walk would pass over refuses a contract asked for (review of #768).
        self.contract_jobs(&installed, &stale, options).await?;
        // A held tenant never has a finished target, so the holds are among the others. A hold an
        // operator released still holds its tenant but no longer the contract, nor does one for
        // repeated numbers (that tenant's data moves like any other's).
        let found = hold::holds_among(&self.db, &stale).await?;
        let (numbers_held, held_beyond) = self.numbers_held(&found, &stale, unbuilt).await?;
        // The held tenants outside the run hold back a contract too (#672): read when the run
        // would contract, unless the numbers' reads above read them already.
        let mut contract_holds = hold::ContractHolds::new(&self.db, &stale, &found, held_beyond);
        let gate = apply::Gate::of(options, input.key, numbers_held, newer);
        let mut holds: Vec<Hold> = found.into_iter().map(|(h, _)| h).collect();
        let (schema, numbers) = self
            .schema_holding(m, input, &gate, &mut contract_holds)
            .await?;
        // The tenants held for repeated numbers now, so the move keeps them held.
        holds.retain(|h| !numbers.held.iter().any(|n| n.tenant == h.tenant));
        holds.extend(numbers.held.iter().cloned());
        let partitions = self.tables_ready(m, options, &stale, due).await?;
        let registry =
            Registry::load(target, &schema.state.catalog()?).map_err(InstallError::Manifests)?;
        let todo = if schema.as_is.is_some() {
            &[][..]
        } else {
            &stale[..]
        };
        let mut moved = if todo.is_empty() {
            Moved::none(holds)
        } else {
            let plan = Plan::new(&registry);
            let compute = options.compute.get();
            #[cfg(feature = "test-clock")]
            let pool = (compute, options.page_input_bytes);
            #[cfg(not(feature = "test-clock"))]
            let pool = (compute, None);
            let runtime = Arc::new(runtime(&registry, input.bundles, pool).await?);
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
                compute,
                write_rows: options.page_write_rows,
                retry: options.retry,
                page_budget: options.page_budget.get(),
                page_statement: recompute::statement_ceiling(
                    options.page_lock.get(),
                    options.page_budget.get(),
                    options.writers_lock,
                ),
                clock: recompute::Clock::of(options),
                audit_body: self.audit_body,
                cascade_wait: options.cascade_wait.get(),
            };
            let numbered = numbers.walk(schema.numbered);
            self.move_tenants(m, input.key, &context, todo, (holds, numbered))
                .await
                .map_err(|e| e.with_waits(schema.cascade))?
        };
        moved.add_numbers(numbers.held);
        Ok(Outcome {
            state: schema.state,
            dev: schema.dev,
            plan: schema.plan,
            plan_sha256: schema.plan_sha256,
            release: schema.release,
            contracted: schema.contracted,
            ran: schema.ran,
            older: schema.as_is.is_some(),
            one_behind: schema.as_is == Some(AsIs::OneBehind),
            newer: gate.newer,
            tenants: moved.reports,
            held: moved.held,
            holds: moved.holds,
            skipped,
            registry,
            partitions,
            cascade: schema.cascade.and(moved.cascade),
            waiting: schema.waiting,
        })
    }

    /// Moves `todo` to the target one tenant after another. Their finished targets are forgotten
    /// first, so a tenant this run stops part way, or holds, is never skipped by a later run; the
    /// tenants moved in full are recorded with `key` in one statement at the end, also when a later
    /// tenant stops the run (a record lost to a crash only moves that tenant again), but for those
    /// whose shipped data waits for a delete job (`Loaded::waiting`), which the next run moves again
    /// until it lands. The tenants moved but kept held for repeated numbers are recorded with
    /// [`zn_sql::control::migrator::HELD_NUMBERS_KEY`] in one more statement (none without them):
    /// every later run visits them, and a contract knows their data moved (docs/decisions.md 7.17
    /// part 4 (2)). `holds` are the
    /// holds among `todo` before; `numbered`, what the walk knows of repeated numbers
    /// ([`NumberedWalk`]).
    async fn move_tenants(
        &self,
        m: &Migrator,
        key: &str,
        context: &tenant::Context<'_>,
        todo: &[TenantId],
        (holds, numbered): (Vec<Hold>, NumberedWalk<'_>),
    ) -> Result<Moved, InstallError> {
        m.forget_synced(todo).await.map_err(InstallError::db(
            "forgetting the targets of the tenants to move",
        ))?;
        let mut before: HashMap<TenantId, Hold> =
            holds.into_iter().map(|h| (h.tenant, h)).collect();
        let mut moved = Moved {
            reports: Vec::with_capacity(todo.len()),
            held: Vec::new(),
            holds: Vec::new(),
            numbers: Vec::new(),
            cascade: cascade::CascadeWaits::default(),
        };
        let walked = self
            .walk(m, context, (todo, numbered), &mut before, &mut moved)
            .await;
        // A tenant with shipments waiting for a delete job is moved again by the next run.
        let done: Vec<TenantId> = moved
            .reports
            .iter()
            .filter(|r| r.data.waiting == 0)
            .map(|r| r.tenant)
            .collect();
        let marked = m.mark_synced(&done, key).await;
        let numbers = m
            .mark_synced(&moved.numbers, zn_sql::control::migrator::HELD_NUMBERS_KEY)
            .await;
        // A refusal says what the data half waited (#793); the caller adds the schema half's.
        walked.map_err(|e| e.with_waits(moved.cascade))?;
        marked.map_err(InstallError::db("recording the tenants' finished target"))?;
        numbers.map_err(InstallError::db(
            "recording the tenants held for their numbers as moved",
        ))?;
        moved.holds = todo.iter().filter_map(|t| before.remove(t)).collect();
        Ok(moved)
    }

    /// The walk of [`Executor::move_tenants`]: each tenant's data half, then its release or its hold,
    /// under the tenant's delete phase key held shared on `m` ([`cascade::try_enter`]), released
    /// once its release or hold row is written, on every path. A tenant with a delete job checking
    /// or deleting its records, or whose logic would point a reference at a record a delete job is
    /// deleting (a held one never), is passed over and the walk goes on; the tenants
    /// passed over are tried again after it, in one wait for the whole run
    /// (`ZN_INSTALL_CASCADE_WAIT_MS`, from the end of the first pass), and those still waiting at
    /// its end are left unmoved, their targets not recorded, and named by `ZN-M096`. A tenant
    /// passed over for its own references is visited again only once none of the records they met
    /// is being deleted any more: until then each poll sends one probe for it
    /// ([`cascade::still_frozen`]) and never takes its phase key.
    async fn walk(
        &self,
        m: &Migrator,
        context: &tenant::Context<'_>,
        (todo, numbered): (&[TenantId], NumberedWalk<'_>),
        before: &mut HashMap<TenantId, Hold>,
        moved: &mut Moved,
    ) -> Result<(), InstallError> {
        let mut waiting: Vec<cascade::Waiting> = Vec::new();
        for &tenant in todo {
            match self
                .visit_tenant(m, context, tenant, &numbered, before, moved)
                .await?
            {
                Visit::Moved => {}
                Visit::NotReady => waiting.push((tenant, None)),
                Visit::Frozen(checked) => waiting.push((tenant, Some(checked))),
            }
        }
        let Some(deadline) = tokio::time::Instant::now().checked_add(context.cascade_wait) else {
            return Err(InstallError::Record(
                "the delete job wait is past the clock".into(),
            ));
        };
        let mut poll = zn_sql::control::migrator::Poll::default();
        let began = tokio::time::Instant::now();
        // Each waiting tenant's place in the run (the first pass keeps the run's order).
        let order: HashMap<TenantId, usize> = waiting
            .iter()
            .enumerate()
            .map(|(i, (t, _))| (*t, i))
            .collect();
        while !waiting.is_empty() {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            tokio::time::sleep(poll.pause(deadline - now)).await;
            // The tenants still frozen are probed only; the others are visited again.
            let (mut still, visit) = cascade::revisit(&self.db, waiting).await?;
            for tenant in visit {
                match self
                    .visit_tenant(m, context, tenant, &numbered, before, moved)
                    .await?
                {
                    Visit::Moved => {}
                    Visit::NotReady => still.push((tenant, None)),
                    Visit::Frozen(checked) => still.push((tenant, Some(checked))),
                }
            }
            // In the run's order again, so `ZN-M096` names the tenants as the walk met them.
            still.sort_by_key(|(t, _)| order.get(t).copied());
            waiting = still;
        }
        moved.cascade.wait(began.elapsed());
        if waiting.is_empty() {
            return Ok(());
        }
        Err(InstallError::DeleteJobs {
            tenants: waiting.iter().map(|(t, _)| t.0).collect(),
            stuck: vec![],
            steps: vec![],
            in_part: false,
            waited_ms: 0,
        })
    }

    /// One tenant of [`Executor::walk`]: its data half, then its release or its hold. Until the
    /// serving release built the numbered fields' unique indexes, a tenant held for repeated numbers
    /// stays held, recorded with the key no target has (so every run visits it, and a contract knows
    /// its data moved), and one this run found repeating under an earlier hold is held for its
    /// numbers once its data moved, recorded the same way; neither is recorded while its shipped
    /// data waits for a delete job.
    async fn tenant_step(
        &self,
        context: &tenant::Context<'_>,
        tenant: TenantId,
        numbered: &NumberedWalk<'_>,
        before: &mut HashMap<TenantId, Hold>,
        moved: &mut Moved,
    ) -> Result<(), InstallError> {
        {
            // Boxed: the data steps' future is large, and the executor's future stays small.
            let mut paging = recompute::Paging::default();
            let held = before.contains_key(&tenant);
            match Box::pin(tenant::sync(context, tenant, held, &mut paging)).await {
                Ok(report) => {
                    let p = report.paging;
                    tracing::info!(
                        tenant = tenant.0,
                        recomputed = report.recomputed,
                        pages = p.pages,
                        longest_page_ms = p.longest_page.as_millis(),
                        longest_compute_ms = p.longest_compute.as_millis(),
                        lock_retries = p.lock_retries,
                        halvings = p.halvings,
                        second_tries = p.second_tries,
                        overruns = p.overruns,
                        growths = p.growths,
                        cancels = p.cancels,
                        settle_halvings = report.data.halvings,
                        "tenant data steps done"
                    );
                    if !numbered.built {
                        // Its data moved; held for its numbers, it is recorded with the held key.
                        let done = report.data.waiting == 0;
                        if before.get(&tenant).is_some_and(|h| h.code == hold::NUMBERS) {
                            tracing::info!(
                                tenant = tenant.0,
                                "tenant still held: its numbers repeat until a run builds the index"
                            );
                            if done {
                                moved.numbers.push(tenant);
                            }
                            return Ok(());
                        }
                        if let Some(why) = numbered.repeating.get(&tenant) {
                            // Its earlier hold ends with its data moved; its numbers still repeat.
                            let h = hold::hold(&self.db, tenant, why).await?;
                            tracing::warn!(
                                tenant = tenant.0,
                                "tenant data moved; still held: its numbers repeat"
                            );
                            before.insert(tenant, h.clone());
                            moved.held.push(h);
                            if done {
                                moved.numbers.push(tenant);
                            }
                            return Ok(());
                        }
                    }
                    // It waits for the tenant's running tick, so a busy lock is tried again.
                    let released =
                        retrying::retrying(context.retry, "the hold's release", async || {
                            hold::release(&self.db, tenant).await
                        })
                        .await?;
                    if released {
                        tracing::info!(tenant = tenant.0, "tenant released");
                    }
                    before.remove(&tenant);
                    moved.reports.push(report);
                }
                Err(e) if hold::holds(&e) => {
                    // What its pages did up to the hold (rule 20): the operator sees how far it got.
                    tracing::error!(
                        tenant = tenant.0,
                        error = %e,
                        pages = paging.pages,
                        longest_page_ms = paging.longest_page.as_millis(),
                        longest_compute_ms = paging.longest_compute.as_millis(),
                        lock_retries = paging.lock_retries,
                        halvings = paging.halvings,
                        second_tries = paging.second_tries,
                        overruns = paging.overruns,
                        growths = paging.growths,
                        cancels = paging.cancels,
                        "tenant held"
                    );
                    let h = hold::hold(&self.db, tenant, &e).await?;
                    before.insert(tenant, h.clone());
                    moved.held.push(h);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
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

    /// Releases `tenant`'s hold as an audited operator action (`zn tenant release`; decisions 5
    /// "Releasing a hold"). The tenant stays refused on every channel until a run moves it, but its
    /// hold no longer holds back the contract (`ZN-M091`), so a new target, such as a fixed module,
    /// reaches it. Taken only between runs: the migration lock is tried once on the owner
    /// connection (no DDL, no wait), and the hold is marked and the audit row written as the
    /// application role in one transaction of that tenant.
    ///
    /// # Errors
    /// `ZN-M134` while an install run holds the migration lock or before the framework migration
    /// that records releases is applied, `ZN-M132` for a tenant not held or already released,
    /// `ZN-M087`, `ZN-M080`, `ZN-M079`.
    pub async fn release_hold(
        &self,
        tenant: TenantId,
        release: &Release,
    ) -> Result<Released, InstallError> {
        self.check_data_role().await?;
        let m = self.migrator().await?;
        let taken = m
            .try_lock()
            .await
            .map_err(InstallError::db("trying the migration lock"))?;
        let not_now = |why| InstallError::ReleaseNotNow {
            tenant: tenant.0,
            why,
        };
        if !taken {
            return Err(not_now(error::NotNow::RunUnderWay));
        }
        // One read of the ledger, under the lock so no run applies the migration meanwhile; a
        // ledger not created yet (`42P01`) has nothing applied.
        let result = match m.applied().await {
            Ok(ids) if ids.iter().any(|id| id == schema::HOLD_RELEASE_MIGRATION) => {
                hold::release_by_operator(&self.db, tenant, release, self.audit_body).await
            }
            Ok(_) => Err(not_now(error::NotNow::NotMigrated)),
            Err(e) if e.sqlstate() == Some("42P01") => Err(not_now(error::NotNow::NotMigrated)),
            Err(e) => Err(InstallError::db("reading the migration ledger")(e)),
        };
        // Ending the connection releases the lock as well; unlocking first lets a run go sooner.
        let unlocked = m.unlock().await;
        let released = result?;
        unlocked.map_err(InstallError::db("releasing the migration lock"))?;
        tracing::warn!(
            tenant = tenant.0,
            code = released.hold.code,
            record = released.record,
            by = release.by(),
            role = released.released_as,
            reason = release.reason(),
            "tenant hold released by an operator; the next install run moves it"
        );
        Ok(released)
    }

    // ── repeated numbers hold their tenants (docs/decisions.md 7.17 part 4) ──

    /// [`apply::schema`]; when the rows of some tenants refuse a numbered field's unique index,
    /// each of them is held (`ZN-H819`, [`InstallError::NumbersHeld`]; [`Executor::hold_numbers`])
    /// and the release is finished without the index ([`apply::without_numbered`]; an approval of
    /// its plan carries over to the plan without the builds only as [`apply::carry`] allows), so one
    /// tenant's records never stop the others' upgrade; the next run builds it again, or, while the
    /// same numbers still repeat and nothing else changed, counts them and waits
    /// ([`apply::Schema::repeats`], whose tenants are held again). Returns what it held; without a
    /// tenant to hold (the drop or the count failed) the run stops with `ZN-H819`.
    async fn schema_holding(
        &self,
        m: &Migrator,
        input: &Input<'_>,
        gate: &apply::Gate,
        holds: &mut hold::ContractHolds<'_>,
    ) -> Result<(apply::Schema, Numbers), InstallError> {
        let planning = (input.target, input.retired, &self.app_role);
        let (field, tenants) = match apply::schema(m, planning, gate, holds).await {
            Ok(schema) => {
                let numbers = match &schema.repeats {
                    Some(r) => {
                        self.hold_numbers(m, (&r.field, input.key), &r.tenants)
                            .await?
                    }
                    None => Numbers::default(),
                };
                return Ok((schema, numbers));
            }
            Err(InstallError::NumberedDuplicates { field, tenants, .. }) if !tenants.is_empty() => {
                (field, tenants)
            }
            Err(e) => return Err(e),
        };
        let numbers = self.hold_numbers(m, (&field, input.key), &tenants).await?;
        let remarked = apply::without_numbered(m, planning, gate.approved.as_deref()).await?;
        // The migrator's record of the re-mark: the release row itself, and this line (hashes are
        // not secrets, and no number is in it).
        tracing::warn!(
            release = remarked.release,
            was = %remarked.was,
            now = %remarked.now,
            carried = remarked.approved.is_some(),
            tenants = tenants.len(),
            field = %field,
            "a numbered field's unique index was refused: the release is recorded and finished without it"
        );
        let mut gate = gate.clone();
        gate.resumes = Some(remarked.release);
        if let Some(approved) = remarked.approved {
            gate.approved = Some(approved);
        }
        let schema = apply::schema(m, planning, &gate, holds).await?;
        Ok((schema, numbers))
    }

    /// Holds each of `tenants` for its repeated numbers of `field` ([`hold::hold_numbers`]) after
    /// writing the key no target has over the finished target of every one of them first
    /// ([`Migrator::hold_synced`]), so every later run visits it while a contract still reads it
    /// behind a release it has not moved under: its time kept, but for one that finished the run's
    /// own target (`key`), stamped now (one statement per page of `SYNC_PAGE` tenants, none for no
    /// tenant). One read transaction per tenant, and a write transaction for each held now.
    async fn hold_numbers(
        &self,
        m: &Migrator,
        (field, key): (&str, &str),
        tenants: &[(i64, u64)],
    ) -> Result<Numbers, InstallError> {
        // Marked first, every one of them: a run that stops between two holds, or after one
        // found already written, leaves no held tenant recorded as up to date. The time is kept,
        // never deleted with the row: a tenant whose data moved under the release still expanded
        // never holds back its contract (docs/decisions.md 7.17 part 4 (2), #849).
        let ids: Vec<TenantId> = tenants.iter().map(|&(t, _)| TenantId(t)).collect();
        m.hold_synced(&ids, key).await.map_err(InstallError::db(
            "marking the targets of the tenants whose numbers repeat",
        ))?;
        let mut out = Numbers::default();
        for &(tenant, count) in tenants {
            let tenant = TenantId(tenant);
            let why = InstallError::NumbersHeld {
                field: field.to_owned(),
                count,
            };
            match hold::hold_numbers(&self.db, tenant, &why).await? {
                hold::NumbersHold::Held(h) | hold::NumbersHold::Same(h) => out.held.push(h),
                hold::NumbersHold::Kept(h) => {
                    tracing::warn!(
                        tenant = tenant.0,
                        code = h.code,
                        "a tenant's records hold numbers more than once; it keeps its earlier hold"
                    );
                }
            }
            out.repeating.insert(tenant, why);
        }
        Ok(out)
    }

    /// The tenants held for repeated numbers (`ZN-H819`, released or not), by id: those among
    /// `found` (the holds of the run's tenants), and, when the settled release did not build the
    /// numbered fields' indexes (`unbuilt`), every other held tenant of the database too; with
    /// them, from the same reads, the other tenants outside the run under an unreleased hold of
    /// another code ([`hold::held_beyond`]), `None` when not read. So a run for a few tenants (a
    /// tenant created) waits for the repeats like a run for all of them, nor records a release per
    /// run. Nothing is read when the indexes are built; a run that would contract then reads the
    /// held tenants outside it on its own ([`hold::ContractHolds::every`]).
    async fn numbers_held(
        &self,
        found: &[(Hold, bool)],
        stale: &[TenantId],
        unbuilt: bool,
    ) -> Result<(Vec<i64>, Option<Vec<i64>>), InstallError> {
        let mut numbers: Vec<i64> = found
            .iter()
            .filter(|(h, _)| h.code == hold::NUMBERS)
            .map(|(h, _)| h.tenant.0)
            .collect();
        let mut held = None;
        if unbuilt {
            let beyond = hold::held_beyond(&self.db, stale).await?;
            numbers.extend(beyond.numbers);
            held = Some(beyond.held);
        }
        Ok((numbers, held))
    }
}

/// What a run installs, read and checked before the migration lock.
struct Input<'a> {
    target: &'a [Manifest],
    retired: &'a zn_schema::Retired,
    /// Each module's checked logic bundle text, by module name.
    bundles: &'a HashMap<String, String>,
    shipped: &'a [shipped::RawFile],
    /// The run's key for the data half ([`sync::key`]).
    key: &'a str,
}

/// What moving the tenants left: the reports of the tenants moved, the ones held, and every hold
/// among them at the end.
struct Moved {
    reports: Vec<TenantReport>,
    held: Vec<Hold>,
    holds: Vec<Hold>,
    /// The tenants whose data moved in full while they stay held for repeated numbers.
    numbers: Vec<TenantId>,
    /// What the data half's waits for delete jobs cost.
    cascade: cascade::CascadeWaits,
}

/// The logic runtime of the data steps: each bundle compiled once (off the async reactor) and loaded
/// per tenant on first use, the holder the server's write path uses too.
async fn runtime(
    registry: &Registry,
    bundles: &HashMap<String, String>,
    (compute, input_bytes): (std::time::Duration, Option<std::num::NonZeroUsize>),
) -> Result<Runtime, InstallError> {
    if bundles.is_empty() {
        return Ok(Runtime::empty());
    }
    let (registry, bundles) = (registry.clone(), bundles.clone());
    let mut pool = install_pool(compute);
    if let Some(bytes) = input_bytes {
        pool.limits.input_bytes = bytes.get();
    }
    let built = tokio::task::spawn_blocking(move || Runtime::new(pool, &registry, &bundles))
        .await
        .map_err(|e| {
            InstallError::Record(format!(
                "compiling the logic bundles: {}",
                zn_sql::task::stopped(&e)
            ))
        })?;
    Ok(built?)
}

/// The engine pool of the data steps: one thread, since they move one tenant at a time and make one
/// compute call at a time (the server's pool has one per core), and its kept runtimes within a
/// budget of two runtimes at their limit (measured memory; the least recently used goes first), a
/// tenant up to all of it, so the tenant being moved keeps its runtimes. Its limits per call are the server's defaults; each compute call asks
/// for `compute` ([`ComputeDeadline`]), and an answer is awaited at least that long plus the
/// engine's grace, so a long deadline is never cut short by the wait.
fn install_pool(compute: std::time::Duration) -> PoolConfig {
    let one = PoolConfig::for_cores(1);
    PoolConfig {
        memory_budget: 2 * one.limits.memory_bytes,
        tenant_memory: 2 * one.limits.memory_bytes,
        call_deadline: one
            .call_deadline
            .max(compute.saturating_add(zn_runtime::ANSWER_GRACE)),
        ..one
    }
}

/// Checks every module's bundle ([`bundle::check`]); returns each checked bundle's text by module
/// name. Blocking.
fn check_bundles(modules: &[Module]) -> Result<HashMap<String, String>, InstallError> {
    let mut bundles = HashMap::new();
    for module in modules {
        if bundle::check(module)?.is_some()
            && let Some(text) = &module.bundle
        {
            bundles.insert(module.name().to_owned(), text.clone());
        }
    }
    Ok(bundles)
}

/// Which tenants a run moves (docs/decisions.md section 5 "Tenants already up to date").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tenants {
    /// The ones whose last finished target has another key than the run's (the default).
    Stale,
    /// Every one, the ones already up to date too: their finished targets are not read and are
    /// forgotten before the walk, as for any tenant moved. The operator's way to bring every tenant
    /// in step after something outside the executor wrote install state (an older binary that
    /// predates `zn_tenant_sync`, a restore) or to repair records changed by hand.
    All,
}

// ── Time partitions (docs/decisions.md 7.7) ──

impl Executor {
    /// The partitioned tables runs make partitions for, instead of
    /// [`zn_sql::partition::TABLES`]: for tests, whose tables are their own.
    #[must_use]
    pub fn with_partitioned(mut self, tables: &'static [zn_sql::partition::Table]) -> Self {
        self.partitioned = tables;
        self
    }

    /// The largest audit record the executor writes (`ZN_AUDIT_BODY_BYTES`), instead of
    /// [`zn_sql::audit::BodyLimit::DEFAULT`].
    #[must_use]
    pub fn with_audit_body(mut self, limit: zn_sql::audit::BodyLimit) -> Self {
        self.audit_body = limit;
        self
    }

    /// The run's partition step, under the migration lock: the current month and
    /// [`Options::partitions_ahead`] months of every partitioned table made, then a pending detach
    /// finished and the indexes made; nothing is dropped (`zn maintain` does that, past the
    /// retention). No statement when no table is partitioned; three or four when nothing is
    /// missing.
    ///
    /// Only a table left without the partition of the current or the next month fails the run (rows
    /// would have nowhere to go); any other failed step is logged and kept in the report, and the
    /// next run or `zn maintain` tries it again, so a maintenance hiccup never blocks a deploy
    /// (docs/decisions.md 7.7 "As built").
    async fn partitions(
        &self,
        m: &Migrator,
        options: &Options,
        now: zn_sql::partition::Month,
    ) -> Result<zn_sql::control::migrator::Report, InstallError> {
        let work = zn_sql::control::migrator::Work {
            tables: self.partitioned,
            app_role: &self.app_role,
            ahead: options.partitions_ahead,
            now,
            keep: &[],
            parent_lock: options.page_lock.get(),
            statement: options.partition_statement,
        };
        let mut report = zn_sql::control::migrator::Report::default();
        m.partitions(&work, &mut report)
            .await
            .map_err(|e| InstallError::Partitions(Box::new(e)))?;
        if let Some(e) = report.fatal() {
            return Err(InstallError::Partitions(Box::new(e)));
        }
        for e in &report.failed {
            tracing::warn!(
                code = e.code(),
                error = %e,
                "a partition step failed; the run goes on and the next run or zn maintain tries it \
                 again"
            );
        }
        Ok(report)
    }

    /// The run's partition step ([`Executor::partitions`]) for the month `due` names (`None`: the
    /// run's first statement found nothing to do, so no statement), then the audit head of every
    /// tenant of `stale` that has none, before the run does anything in it: a tenant made after the
    /// audit log's migration gets it here, on the owner connection, since the control role that
    /// creates tenants cannot write a tenant table (docs/decisions.md 7.7 "As built"). No head
    /// statement when every tenant is up to date; a head made is never changed.
    async fn tables_ready(
        &self,
        m: &Migrator,
        options: &Options,
        stale: &[TenantId],
        due: Option<zn_sql::partition::Month>,
    ) -> Result<zn_sql::control::migrator::Report, InstallError> {
        let report = match due {
            Some(now) => self.partitions(m, options, now).await?,
            None => zn_sql::control::migrator::Report::default(),
        };
        m.audit_heads(stale)
            .await
            .map_err(InstallError::db("making the tenants' audit heads"))?;
        Ok(report)
    }

    /// The run's first statement after the lock: the installed state, the check that its backend
    /// holds the lock (`ZN-M166`), and whether the partition step has work, as the month it works
    /// from (`None`: nothing to do, so an idle run skips the step; rule 17, docs/decisions.md 5
    /// "Tenants already up to date"), whether the settled release did not build the numbered
    /// fields' unique indexes (7.17 part 4), and what the ledger holds that this binary does not
    /// know ([`Executor::with_framework`]).
    async fn first_read(&self, m: &Migrator, options: &Options) -> Result<FirstRead, InstallError> {
        let now = zn_sql::partition::Month::now();
        let due =
            zn_sql::control::migrator::Due::of(self.partitioned, options.partitions_ahead, now);
        let (releases, partitions_due, newer) =
            apply::held_releases(m, &due, self.framework.as_deref()).await?;
        // The settled release did not build the numbered fields' indexes (7.17 part 4).
        let unbuilt = releases.settled.is_some() && !releases.numbered.settled;
        Ok(FirstRead {
            installed: releases.state,
            due: partitions_due.then_some(now),
            unbuilt,
            newer,
        })
    }

    /// The tenants of `tenants` whose data half has not reached `input.key`, and how many have: one
    /// statement for every tenant (a page of 10,000 at a time) reads the ones already up to date;
    /// none when every tenant moves. (Moved out of `locked` for its length when the audit records
    /// came.)
    async fn stale(
        m: &Migrator,
        input: &Input<'_>,
        tenants: &[TenantId],
        options: &Options,
    ) -> Result<(Vec<TenantId>, usize), InstallError> {
        let synced: std::collections::HashSet<TenantId> = if options.tenants == Tenants::All {
            std::collections::HashSet::new()
        } else {
            m.synced_among(input.key, tenants)
                .await
                .map_err(InstallError::db("reading the tenants already up to date"))?
                .into_iter()
                .collect()
        };
        let stale = tenants
            .iter()
            .copied()
            .filter(|t| !synced.contains(t))
            .collect();
        Ok((stale, synced.len()))
    }
}

/// The default wait of a run that makes columns nullable, between recording them and dropping
/// their `NOT NULL` (`ZN_RELAX_WAIT_MS`): 30 s, above the 14.4 s the server's defaults need (a
/// refresh of 2 s jittered by a fifth and read within 2 s, the scanners' 1 s wait and 8 s statement
/// timeout, and 1 s of margin; docs/decisions.md section 3 "A field made optional during a rolling
/// deploy").
pub const RELAX_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

// ── Every module's install record can be written | AUDIT-1 part 2 (docs/decisions.md 7.7) ──

/// Refuses a module whose `module.install` record would be refused (a version over
/// `MODULE_VERSION_MAX` characters, which `zn check` does not cap yet), before the lock and any DDL:
/// found only at the per-tenant record, it would leave the schema half committed and every tenant
/// half installed.
///
/// # Errors
/// `ZN-A562`.
fn recordable(target: &[Manifest]) -> Result<(), InstallError> {
    for manifest in target {
        let m = &manifest.module;
        zn_sql::audit::Body::module_install(&m.name, None, Some(&m.version), None)
            .map_err(InstallError::Audit)?;
    }
    Ok(())
}

// ── the installed numbered fields' indexes (docs/decisions.md 7.17 part 4, #573) ──

impl Executor {
    /// [`Executor::installed`] with what else `zn plan` needs to plan and show what a run would do
    /// ([`Installed`]), from one read of the releases.
    ///
    /// # Errors
    /// `ZN-M080`, `ZN-M079`.
    pub async fn installed_numbered(&self) -> Result<Installed, InstallError> {
        let m = self.migrator().await?;
        let releases = apply::releases(&m).await?;
        let dev = m
            .has_flag(DEV)
            .await
            .map_err(InstallError::db("reading the dev flag"))?;
        Ok(Installed {
            dev,
            numbered_held: releases.numbered.settled,
            ids: apply::settled_ids(releases.ids.settled),
            pending: apply::pending_contract(&releases, &self.app_role),
            state: releases.state.clone(),
            releases: Some(releases),
        })
    }
}

/// What is installed, as `zn plan` reads it ([`Executor::installed_numbered`]).
#[derive(Debug)]
pub struct Installed {
    /// The newest settled release's state; empty on a fresh database.
    pub state: State,
    /// The database is flagged `dev`.
    pub dev: bool,
    /// The settled release was recorded by a framework that builds the installed numbered fields'
    /// unique indexes (`zn_schema::PlanInput::numbered_held`).
    pub numbered_held: bool,
    /// How a plan from it makes ids (`zn_schema::PlanInput::ids`; decisions 5 "Ids generated
    /// always").
    pub ids: zn_schema::Ids,
    /// The contract still waiting, which a new release runs first (#985).
    pub pending: Option<PendingContract>,
    /// The releases as they were read, for [`Installed::answer`]; `None` before the first run.
    releases: Option<apply::Releases>,
}

impl Installed {
    /// A database before its first install run.
    #[must_use]
    pub fn nothing() -> Self {
        Self {
            state: State::default(),
            dev: false,
            numbered_held: false,
            ids: zn_schema::Ids::Adopt,
            pending: None,
            releases: None,
        }
    }

    /// The plan a run would make from it to `target`, as `zn plan` shows it: the same function a
    /// run plans with ([`apply::plan_next`]), so the two never differ.
    ///
    /// # Errors
    /// `ZN-M079` for a state whose names do not read; the planner's findings.
    pub fn plan(
        &self,
        target: &[Manifest],
        retired: &zn_schema::Retired,
        app_role: &AppRole,
        keep_path_indexes: bool,
    ) -> Result<zn_schema::Plan, InstallError> {
        let how = (false, self.numbered_held, keep_path_indexes, self.ids);
        let kept = self.kept();
        apply::plan_next((&self.state, &kept), target, retired, app_role, how)
    }

    /// The bridges of `target` that wait, each with the modules it waits for, as a run would take
    /// them (docs/decisions.md 5 "A held bridge"). `serves`: [`Installed::answer`]'s, since the
    /// release before takes them from its own record.
    #[must_use]
    pub fn waiting(&self, target: &[Manifest], serves: Option<AsIs>) -> Vec<zn_schema::Held> {
        match &self.releases {
            Some(r) => r.waiting(target, serves == Some(AsIs::OneBehind)),
            None => {
                let none = bridges::Recorded::default();
                none.modules(&self.state, target).held().to_vec()
            }
        }
    }

    /// What the settled release recorded of the bridges that waited, and its loose columns.
    fn kept(&self) -> bridges::Recorded {
        let releases = self.releases.as_ref();
        releases.map_or_else(bridges::Recorded::default, |r| r.kept.clone())
    }

    /// What `zn migrate` answers toward `target`, for `zn plan`: `Some` when the target serves with
    /// nothing planned, `None` when it plans. `newer`: the framework migrations of the ledger this
    /// binary does not know; `downgrade`: with `--downgrade`.
    ///
    /// # Errors
    /// The refusal a run would answer: `ZN-M084`, `ZN-M085`, `ZN-M086`, `ZN-M114`.
    pub fn answer(
        &self,
        target: &[Manifest],
        newer: &[String],
        downgrade: bool,
    ) -> Result<Option<AsIs>, InstallError> {
        let asked = stand::Asked {
            newer,
            downgrade,
            resumes: None,
        };
        match &self.releases {
            Some(r) => stand::answer(r, target, asked),
            None => stand::answer(&apply::from_rows(Vec::new())?, target, asked),
        }
    }

    /// The release still `expanding`: a run is at it, or one stopped part way.
    #[must_use]
    pub fn unfinished(&self) -> Option<i64> {
        let releases = self.releases.as_ref()?;
        releases.expanding.as_ref().map(|e| e.id)
    }
}

// ── repeated numbers hold their tenants (docs/decisions.md 7.17 part 4) ──

/// The tenants a run found repeating numbers (docs/decisions.md 7.17 part 4).
#[derive(Debug, Default)]
struct Numbers {
    /// The holds for repeated numbers the run wrote, or found already written with the same text.
    held: Vec<Hold>,
    /// Every tenant found repeating, with the hold it gets: also one that keeps an earlier hold,
    /// which the walk holds for its numbers once its data moved.
    repeating: HashMap<TenantId, InstallError>,
}

/// What the walk of a run knows of repeated numbers.
#[derive(Debug, Clone, Copy)]
struct NumberedWalk<'a> {
    /// The serving release built the numbered fields' unique indexes ([`apply::Schema::numbered`]).
    built: bool,
    repeating: &'a HashMap<TenantId, InstallError>,
}

impl Moved {
    /// The tenants a run held for repeated numbers (`held`), also those it did not move, each listed
    /// once: one the walk held again for another reason keeps that hold only.
    fn add_numbers(&mut self, held: Vec<Hold>) {
        for h in held {
            if !self.holds.iter().any(|o| o.tenant == h.tenant) {
                self.holds.push(h.clone());
            }
            if !self.held.iter().any(|o| o.tenant == h.tenant) {
                self.held.push(h);
            }
        }
    }

    /// No tenant moved: only the `holds` there were.
    fn none(holds: Vec<Hold>) -> Self {
        Self {
            reports: Vec::new(),
            held: Vec::new(),
            holds,
            numbers: Vec::new(),
            cascade: cascade::CascadeWaits::default(),
        }
    }
}

impl Numbers {
    /// What the walk knows of repeated numbers, `built` when the serving release built the numbered
    /// fields' unique indexes.
    fn walk(&self, built: bool) -> NumberedWalk<'_> {
        NumberedWalk {
            built,
            repeating: &self.repeating,
        }
    }
}

// ── a tenant whose delete jobs rely on its data is passed over, not waited for alone (rv768) ──

impl Executor {
    /// One tenant of [`Executor::walk`] when it is ready ([`cascade::try_enter`]): its data half,
    /// then its release or its hold, its phase key released after on every path.
    /// [`Visit::NotReady`] when it is not ready (nothing of it changed), [`Visit::Frozen`] when a
    /// reference its logic sets would point at a record a delete job is deleting
    /// ([`InstallError::Frozen`]: the page or load that met it rolled back; steps committed before
    /// it stay and the next visit resumes after them).
    async fn visit_tenant(
        &self,
        m: &Migrator,
        context: &tenant::Context<'_>,
        tenant: TenantId,
        numbered: &NumberedWalk<'_>,
        before: &mut HashMap<TenantId, Hold>,
        moved: &mut Moved,
    ) -> Result<Visit, InstallError> {
        let held = before.contains_key(&tenant);
        if !cascade::try_enter(m, &self.db, tenant, held, &mut moved.cascade).await? {
            return Ok(Visit::NotReady);
        }
        let stepped = self
            .tenant_step(context, tenant, numbered, before, moved)
            .await;
        match stepped {
            Ok(()) => cascade::leave(m, tenant).await.map(|()| Visit::Moved),
            // Its logic would point a reference at a record a delete job is deleting: what met it
            // rolled back, the tenant waits for the job like one whose job relies on its data.
            Err(InstallError::Frozen {
                model,
                target,
                checked,
            }) => {
                tracing::info!(
                    tenant = tenant.0,
                    model,
                    target,
                    "tenant passed over: a reference its logic sets points at a record a delete \
                     job is deleting"
                );
                cascade::leave(m, tenant)
                    .await
                    .map(|()| Visit::Frozen(checked))
            }
            Err(e) => {
                cascade::leave_quietly(m, tenant).await;
                Err(e)
            }
        }
    }

    /// With [`Options::contract`], `ZN-M091` when a tenant of the run (`stale`) has a live delete
    /// job, in any state ([`cascade::passed_over`], over the `installed` tables): the walk may pass
    /// it over (a job checking or deleting relies on its data; in any live state its records may
    /// meet a reference the tenant's logic sets, [`InstallError::Frozen`]), so it would not finish
    /// the data steps of the release the contract closes. Before the schema half, so nothing is
    /// changed; nothing read without it.
    ///
    /// # Errors
    /// `ZN-M091`; `ZN-M080`.
    async fn contract_jobs(
        &self,
        installed: &release::State,
        stale: &[TenantId],
        options: &Options,
    ) -> Result<(), InstallError> {
        if !options.contract {
            return Ok(());
        }
        let tables: Vec<String> = installed.tables.iter().map(|t| t.table.clone()).collect();
        let waiting = cascade::passed_over(&self.db, &tables, stale).await?;
        if waiting.is_empty() {
            return Ok(());
        }
        Err(InstallError::ContractJobs {
            release: None,
            tenants: waiting.iter().map(|t| t.0).collect(),
            new_target: false,
            waited_ms: 0,
        })
    }
}

/// What one visit of a tenant in [`Executor::walk`] did.
enum Visit {
    /// Its data half ran, then its release or its hold.
    Moved,
    /// Not ready: a delete job checks or deletes its records; nothing of it changed.
    NotReady,
    /// Passed over for a reference its logic sets ([`InstallError::Frozen`]): the targets met,
    /// probed before the next visit ([`cascade::still_frozen`]).
    Frozen(Vec<Checked>),
}

// ── an older binary on a newer database (docs/decisions.md 5, #986) ──

/// What a run reads first ([`Executor::first_read`]).
struct FirstRead {
    /// The settled release's state.
    installed: release::State,
    /// The month the partition step works from; `None` when it has nothing to do.
    due: Option<zn_sql::partition::Month>,
    /// The settled release did not build the numbered fields' unique indexes.
    unbuilt: bool,
    /// The ledger's framework migrations this binary does not know.
    newer: Vec<String>,
}

impl Executor {
    /// The framework migrations this binary knows, by id: a run then sees a database a newer zn
    /// migrated and plans nothing there it was not told to (`ZN-M114`). Every caller outside this
    /// crate's tests gives them (`zn_server::startup::executor` builds them all); without the list
    /// nothing is compared.
    #[must_use]
    pub fn with_framework(mut self, ids: &[&str]) -> Self {
        self.framework = Some(ids.iter().map(|&id| id.to_owned()).collect());
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_install_pool_is_one_thread_keeping_two_runtimes_within_their_memory() {
        let pool = install_pool(ComputeDeadline::DEFAULT.get());
        let one = PoolConfig::for_cores(1);
        assert_eq!(pool.threads, 1);
        assert_eq!(pool.memory_budget, 2 * pool.limits.memory_bytes);
        assert_eq!(pool.tenant_memory, pool.memory_budget);
        assert_eq!(pool.limits, one.limits, "the server's limits per call");
        assert!(
            pool.threads * pool.limits.memory_bytes <= pool.memory_budget,
            "the pool's own rule: the running runtime fits in the budget"
        );
        assert_eq!(pool.call_deadline, one.call_deadline, "10 s covers 1 s");
        let longest = install_pool(std::time::Duration::from_millis(ComputeDeadline::MAX_MS));
        assert_eq!(
            longest.call_deadline,
            std::time::Duration::from_millis(ComputeDeadline::MAX_MS) + zn_runtime::ANSWER_GRACE,
            "the answer is awaited past the longest deadline"
        );
        assert!(longest.validate().is_ok(), "a valid pool");
    }
}
