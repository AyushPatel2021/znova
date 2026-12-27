//! The install waits for delete jobs too big for one request (docs/decisions.md 5 "The install waits
//! for delete jobs"), in both halves.
//!
//! - **The schema half.** A step that adds a foreign key into a table the installed release has (a
//!   new reference, a new link table's target key, an action change), which Postgres does not yet
//!   hold as planned, changes the edges a live delete job may delete along. Before such a phase runs,
//!   the tenants with a live job of a root model whose reach holds one of those tables are listed
//!   across tenants (`zn_cascade_tenants`); the held ones have their jobs that deleted nothing yet
//!   refused (the breaker), and the run waits for the rest (the drain) holding the edge key
//!   exclusive, so no new job starts meanwhile, up to `ZN_INSTALL_CASCADE_WAIT_MS`, then refuses with
//!   `ZN-M096`. Right before the first such step the key is taken again and the listing read once
//!   more, and the key is held until the last such step commits. Plans without such a step send
//!   nothing more.
//! - **The data half.** Before a tenant's data step, its phase key is held shared on the migrator's
//!   connection and its jobs read: a job checking or deleting its records relies on the computed
//!   values the step may change, so the step waits for it by the same rule. A held tenant never waits
//!   (its jobs cannot move while it is held): its `checking` jobs are refused, and its jobs in
//!   `deleting` or `blocked` resume after the move.
//!
//! Every key is taken with a `try` form and polled under the wait (the migrator's connection runs
//! without a statement timeout), and released on every path.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

use tokio::time::Instant;
use zn_engine::manifest::{FieldKind, OnDelete as Action};
use zn_engine::registry::{Model, ModelRef, Registry};
use zn_schema::{Phase, Plan};
use zn_sql::Db;
use zn_sql::across::{MAX_CASCADE_LIMIT, MAX_HELD_LIMIT};
use zn_sql::cascade::{BEFORE_NO_RETURN, JOB_TABLE, LIVE, PHASE, WORK_TABLE};
use zn_sql::control::Migrator;
use zn_sql::control::migrator::Poll;
use zn_sql::ddl::{DdlOp, ForeignKey, OnDelete};
use zn_sql::query::{CmpOp, Col, Cond, Dir, OrderBy, Select, TableRef, TenantId, Value};

use crate::error::InstallError;
use crate::pages::{number, quoted};
use crate::release::State;

/// The code a refused job carries: the install refused it.
const REFUSED_BY: &str = "ZN-M096";
/// The state a held tenant's job is refused in before its data step.
const CHECKING: &str = "checking";
/// The state of a job waiting for an outside referrer to go: no wait of the install brings that,
/// so a contract finding only such jobs refuses at once (#793).
const BLOCKED: &str = "blocked";
/// How long a wait goes before its first log line, then between two.
const LOG_FIRST: Duration = Duration::from_secs(5);
const LOG_EVERY: Duration = Duration::from_secs(60);

/// How long an install waits for delete jobs before `ZN-M096`: the operator setting
/// `ZN_INSTALL_CASCADE_WAIT_MS`, which `zn migrate --cascade-wait-ms` overrides for one run. 0
/// refuses at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CascadeWait(Duration);

impl CascadeWait {
    /// The environment variable that sets it, in milliseconds.
    pub const VAR: &'static str = "ZN_INSTALL_CASCADE_WAIT_MS";
    /// The shortest wait, in milliseconds: none.
    pub const MIN_MS: u64 = 0;
    /// The longest wait, in milliseconds: a day.
    pub const MAX_MS: u64 = 86_400_000;
    /// The default: 15 minutes.
    pub const DEFAULT: Self = Self(Duration::from_mins(15));

    /// A wait of `ms` milliseconds.
    ///
    /// # Errors
    /// `ZN-M102` when `ms` is above [`CascadeWait::MAX_MS`].
    pub fn new(ms: u64) -> Result<Self, InstallError> {
        if (Self::MIN_MS..=Self::MAX_MS).contains(&ms) {
            Ok(Self(Duration::from_millis(ms)))
        } else {
            Err(InstallError::CascadeWaitMs {
                given: ms.to_string(),
            })
        }
    }

    /// The setting as written in the environment or on the command line: decimal digits only
    /// (milliseconds), surrounding white space ignored.
    ///
    /// # Errors
    /// `ZN-M102` when `text` is not a whole number from [`CascadeWait::MIN_MS`] to
    /// [`CascadeWait::MAX_MS`]; the error quotes at most its first 32 characters.
    pub fn parse(text: &str) -> Result<Self, InstallError> {
        let refused = || InstallError::CascadeWaitMs {
            given: quoted(text),
        };
        number(text)
            .ok_or_else(refused)
            .and_then(|n| Self::new(n).map_err(|_| refused()))
    }

    /// The setting from the environment through `get` (unset: [`CascadeWait::DEFAULT`]).
    ///
    /// # Errors
    /// `ZN-M102`, as [`CascadeWait::parse`].
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Self, InstallError> {
        get(Self::VAR).map_or(Ok(Self::DEFAULT), |text| Self::parse(&text))
    }

    /// The wait.
    #[must_use]
    pub const fn get(self) -> Duration {
        self.0
    }
}

impl Default for CascadeWait {
    fn default() -> Self {
        Self::DEFAULT
    }
}

// ── the schema half ──

/// The steps of a plan's expand phase that change the foreign keys into installed tables, and the
/// root tables whose live delete jobs they wait for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EdgeSteps {
    /// The root tables a live job of which may delete from a table these steps point at.
    pub models: Vec<String>,
    /// The constraint names of the steps, in plan order.
    pub names: Vec<String>,
    /// The runs of adjacent steps among the phase's steps, each its first and last position, in
    /// plan order and never empty: the edge key is held over each run and free between them
    /// (another step in between may be a long index build).
    pub runs: Vec<(usize, usize)>,
}

/// The delete action letter Postgres holds for `action` (`pg_constraint.confdeltype`).
fn letter(action: &OnDelete) -> char {
    match action {
        OnDelete::Restrict => 'r',
        OnDelete::Cascade => 'c',
        OnDelete::SetNull(_) => 'n',
    }
}

/// Whether `fk`, a step of the plan, changes what Postgres holds: absent, or with `replace` absent
/// or of another action (`action`, the letter Postgres holds, `None` when absent). A resumed run
/// whose keys are already in place, or a replace of the same action, changes nothing.
fn changes(fk: &ForeignKey, action: Option<char>) -> bool {
    if fk.replace {
        action != Some(letter(&fk.on_delete))
    } else {
        action.is_none()
    }
}

/// The expand steps of `plan` that add a foreign key into a table `installed` has, as Postgres
/// does not hold it yet, with the root tables to wait for; `None` without one, at no statement for
/// a plan that adds no key into an installed table and one per such key otherwise (the read the
/// step's own presence check makes).
///
/// # Errors
/// `ZN-M080` for a database error; `ZN-M077` when the installed manifests do not load.
pub(crate) async fn edge_steps(
    m: &Migrator,
    plan: &Plan,
    installed: &State,
) -> Result<Option<EdgeSteps>, InstallError> {
    let tables: HashSet<&str> = installed.tables.iter().map(|t| t.table.as_str()).collect();
    let mut found: Vec<(usize, &ForeignKey)> = Vec::new();
    let phase = plan.steps.iter().filter(|s| s.phase == Phase::Expand);
    for (i, step) in phase.enumerate() {
        let DdlOp::AddForeignKey(fk) = &step.op else {
            continue;
        };
        if !tables.contains(fk.ref_table.as_str()) {
            continue;
        }
        let action = m
            .fk_action(&fk.table, &fk.name)
            .await
            .map_err(InstallError::db("reading a foreign key's action"))?;
        if changes(fk, action) {
            found.push((i, fk));
        }
    }
    if found.is_empty() {
        return Ok(None);
    }
    let registry = Registry::load(&installed.target, &installed.catalog()?)
        .map_err(InstallError::Manifests)?;
    let into: BTreeSet<&str> = found.iter().map(|(_, fk)| fk.ref_table.as_str()).collect();
    Ok(Some(EdgeSteps {
        models: roots(&registry, &into, &tables),
        names: found
            .iter()
            .map(|(_, fk)| fk.name.as_str().to_owned())
            .collect(),
        runs: runs(found.iter().map(|&(i, _)| i)),
    }))
}

/// The tables of the root models whose delete reaches a table of `into` (the model itself, and
/// every model a chain of `cascade` references from it leads to), from the installed registry,
/// plus every installed table no model of the registry holds (a model retired but kept, whose
/// jobs an older release may have started). Sorted.
fn roots(registry: &Registry, into: &BTreeSet<&str>, installed: &HashSet<&str>) -> Vec<String> {
    let mut up: HashMap<ModelRef, Vec<ModelRef>> = HashMap::new();
    for model in registry.models() {
        for f in model.fields() {
            if let (
                FieldKind::Ref {
                    on_delete: Action::Cascade,
                    ..
                },
                Some(target),
            ) = (&f.kind, f.target)
            {
                up.entry(model.handle()).or_default().push(target);
            }
        }
    }
    let table = |r: ModelRef| {
        registry
            .models()
            .iter()
            .find(|m| m.handle() == r)
            .map(|m| m.table.as_str().to_owned())
    };
    let mut seen: HashSet<ModelRef> = registry
        .models()
        .iter()
        .filter(|m| into.contains(m.table.as_str()))
        .map(Model::handle)
        .collect();
    let mut todo: Vec<ModelRef> = seen.iter().copied().collect();
    while let Some(next) = todo.pop() {
        for &parent in up.get(&next).map_or(&[][..], Vec::as_slice) {
            if seen.insert(parent) {
                todo.push(parent);
            }
        }
    }
    let held: HashSet<&str> = registry.models().iter().map(|m| m.table.as_str()).collect();
    let mut out: BTreeSet<String> = seen.into_iter().filter_map(table).collect();
    out.extend(
        installed
            .iter()
            .filter(|t| !held.contains(**t))
            .map(|t| (*t).to_owned()),
    );
    out.into_iter().collect()
}

/// The schema half's hold of one run: the steps, the data connection the listings run on, the
/// wait, and whether the edge key is held now.
pub(crate) struct EdgeHold<'a> {
    db: &'a Db,
    steps: EdgeSteps,
    wait: Duration,
    held: bool,
    waits: CascadeWaits,
}

impl<'a> EdgeHold<'a> {
    pub(crate) fn new(db: &'a Db, steps: EdgeSteps, wait: Duration) -> Self {
        Self {
            db,
            steps,
            wait,
            held: false,
            waits: CascadeWaits::default(),
        }
    }

    /// What its waits cost so far.
    pub(crate) fn waits(&self) -> CascadeWaits {
        self.waits
    }

    /// Whether the phase's step at `i` starts a run of trigger steps: the key is taken before it.
    pub(crate) fn starts(&self, i: usize) -> bool {
        self.steps.runs.iter().any(|&(first, _)| first == i)
    }

    /// Whether the phase's step at `i` ends a run of trigger steps: the key is released after it.
    pub(crate) fn ends(&self, i: usize) -> bool {
        self.steps.runs.iter().any(|&(_, last)| last == i)
    }

    /// The tenants with a live job of the steps' root tables, every page.
    async fn listed(&self) -> Result<Vec<TenantId>, InstallError> {
        self.db
            .cascade_pages(&self.steps.models, MAX_CASCADE_LIMIT, |_| true)
            .await
            .map_err(InstallError::db(
                "listing the tenants with live delete jobs (zn_cascade_tenants, from \
                 sql-0012-cascade-tenants: run zn migrate)",
            ))
    }

    fn refusal(&self, tenants: &[TenantId], stuck: &[TenantId], in_part: bool) -> InstallError {
        InstallError::DeleteJobs {
            tenants: tenants.iter().map(|t| t.0).collect(),
            stuck: stuck.iter().map(|t| t.0).collect(),
            steps: self.steps.names.clone(),
            in_part,
            waited_ms: 0,
        }
    }

    /// Before the release is recorded: one listing; with live jobs, the breaker, then the drain
    /// holding the edge key, which is released once none is left (the steps before the first key
    /// may be long index builds; [`EdgeHold::take`] takes it again before each run of them).
    ///
    /// # Errors
    /// `ZN-M096` past the wait or when a held tenant's job cannot move; `ZN-M080`; `ZN-M079` when
    /// the key was not held at its release.
    pub(crate) async fn precheck(&mut self, m: &Migrator) -> Result<(), InstallError> {
        let listed = self.listed().await?;
        if listed.is_empty() {
            return Ok(());
        }
        let deadline = Instant::now() + self.wait;
        let drained = self.drain(m, listed, deadline, false).await;
        let released = self.release(m).await;
        drained?;
        released
    }

    /// Right before the first step of each run: the edge key, then the listing again, whose
    /// snapshot comes after every start that held the key ended; live jobs started since the
    /// pre-check, or since the run before released the key, are drained in phase. The key stays
    /// held until [`EdgeHold::release`]. A refusal here says the phase ran in part: the release is
    /// recorded before its first step, so the next run resumes it, also when the first trigger is
    /// the phase's first step.
    ///
    /// # Errors
    /// As [`EdgeHold::precheck`], the key released first.
    pub(crate) async fn take(&mut self, m: &Migrator) -> Result<(), InstallError> {
        let in_part = true;
        let deadline = Instant::now() + self.wait;
        let taken = self.lock(m, deadline, in_part).await;
        let drained = match taken {
            Ok(()) => match self.listed().await {
                Ok(listed) if listed.is_empty() => Ok(()),
                Ok(listed) => self.drain(m, listed, deadline, in_part).await,
                Err(e) => Err(e),
            },
            Err(e) => Err(e),
        };
        if let Err(e) = drained {
            self.release_quietly(m).await;
            return Err(e);
        }
        Ok(())
    }

    /// Releases the edge key when held.
    ///
    /// # Errors
    /// `ZN-M079` when this session did not hold it; `ZN-M080`.
    pub(crate) async fn release(&mut self, m: &Migrator) -> Result<(), InstallError> {
        if !self.held {
            return Ok(());
        }
        self.held = false;
        let held = m
            .unlock_edge()
            .await
            .map_err(InstallError::db("releasing the delete jobs' edge key"))?;
        if held {
            Ok(())
        } else {
            Err(InstallError::Record(
                "the delete jobs' edge key was not held by this backend at its release".to_owned(),
            ))
        }
    }

    /// [`EdgeHold::release`] on a path that already failed: the first error is the one reported,
    /// so a failed release is logged (the connection's end releases the key in any case).
    pub(crate) async fn release_quietly(&mut self, m: &Migrator) {
        if let Err(error) = self.release(m).await {
            tracing::warn!(%error, "the delete jobs' edge key was not released cleanly");
        }
    }

    /// Takes the edge key exclusive, polling while a start holds it shared, up to `deadline`.
    async fn lock(
        &mut self,
        m: &Migrator,
        deadline: Instant,
        in_part: bool,
    ) -> Result<(), InstallError> {
        if self.held {
            return Ok(());
        }
        let mut poll = Poll::default();
        loop {
            if m.try_edge_lock()
                .await
                .map_err(InstallError::db("taking the delete jobs' edge key"))?
            {
                self.held = true;
                return Ok(());
            }
            let now = Instant::now();
            if now >= deadline {
                // No tenant is known yet: a start holding the key so long is a stalled session.
                return Err(self.refusal(&[], &[], in_part));
            }
            tokio::time::sleep(poll.pause(deadline - now)).await;
        }
    }

    /// The breaker for `listed`, then the wait holding the edge key until no tenant is listed: a
    /// held tenant listed again after the breaker has a job past its point of no return, which
    /// cannot move while it is held, so the run refuses at once.
    async fn drain(
        &mut self,
        m: &Migrator,
        listed: Vec<TenantId>,
        deadline: Instant,
        in_part: bool,
    ) -> Result<(), InstallError> {
        let began = Instant::now();
        let drained = self.drained(m, listed, deadline, in_part).await;
        self.waits.wait(began.elapsed());
        drained
    }

    /// [`EdgeHold::drain`]'s body, timed by it.
    async fn drained(
        &mut self,
        m: &Migrator,
        listed: Vec<TenantId>,
        deadline: Instant,
        in_part: bool,
    ) -> Result<(), InstallError> {
        let held = self.breaker(&listed).await?;
        self.lock(m, deadline, in_part).await?;
        let mut listed = if held.is_empty() {
            listed
        } else {
            self.listed().await?
        };
        let stuck: Vec<TenantId> = listed
            .iter()
            .copied()
            .filter(|t| held.contains(t))
            .collect();
        if !stuck.is_empty() {
            return Err(self.refusal(&listed, &stuck, in_part));
        }
        let (start, mut logged) = (Instant::now(), None::<Instant>);
        let mut poll = Poll::default();
        while !listed.is_empty() {
            let now = Instant::now();
            if now >= deadline {
                return Err(self.refusal(&listed, &[], in_part));
            }
            let due = logged.map_or(start + LOG_FIRST, |at| at + LOG_EVERY);
            if now >= due {
                logged = Some(now);
                tracing::warn!(
                    tenants = listed.len(),
                    first = listed.first().map_or(0, |t| t.0),
                    waited_ms = now.duration_since(start).as_millis(),
                    steps = %self.steps.names.join(", "),
                    "waiting for delete jobs before adding foreign keys into the tables they delete from"
                );
            }
            tokio::time::sleep(poll.pause(deadline - now)).await;
            listed = self.listed().await?;
        }
        Ok(())
    }

    /// The breaker: the held tenants among `listed` (one listing per page of held tenants) have
    /// their jobs of the steps' root tables that deleted nothing yet refused, one statement each;
    /// answers the held ones.
    async fn breaker(&mut self, listed: &[TenantId]) -> Result<HashSet<TenantId>, InstallError> {
        let among: HashSet<TenantId> = listed.iter().copied().collect();
        let held = self
            .db
            .held_pages(None, MAX_HELD_LIMIT, |t| among.contains(&t))
            .await
            .map_err(InstallError::db("listing the held tenants"))?;
        for &tenant in &held {
            let n = refuse(self.db, tenant, &BEFORE_NO_RETURN, Some(&self.steps.models)).await?;
            self.waits.refused(n);
        }
        Ok(held.into_iter().collect())
    }
}

/// Refuses `tenant`'s jobs in `states` (of `models` when given) with `ZN-M096`, in its own
/// transaction, and logs how many (tenant id and count only).
async fn refuse(
    db: &Db,
    tenant: TenantId,
    states: &[&str],
    models: Option<&[String]>,
) -> Result<usize, InstallError> {
    let failed = || InstallError::db("refusing a held tenant's delete jobs");
    let tx = db.begin(tenant).await.map_err(failed())?;
    let refused = tx.refuse_jobs(states, models, REFUSED_BY).await;
    let ids = match refused {
        Ok(ids) => ids,
        Err(e) => {
            // The refusal's own error is the one reported; the rollback only ends the transaction.
            drop(tx.rollback().await);
            return Err(failed()(e));
        }
    };
    tx.commit().await.map_err(failed())?;
    if !ids.is_empty() {
        tracing::warn!(
            tenant = tenant.0,
            jobs = ids.len(),
            code = REFUSED_BY,
            "a held tenant's delete jobs were refused: they cannot move while it is held"
        );
    }
    Ok(ids.len())
}

// ── the data half ──

/// Whether `tenant` has a job in one of `states`: one statement that sets the tenant itself.
async fn has_job(db: &Db, tenant: TenantId, states: &[&str]) -> Result<bool, InstallError> {
    let ident = |name: &str| {
        zn_sql::Ident::new(name).map_err(|e| InstallError::Record(format!("{name}: {e}")))
    };
    let alias = ident("c")?;
    let state = Col {
        alias: alias.clone(),
        column: ident("state")?,
    };
    let select = Select {
        tenant,
        from: TableRef {
            table: ident(JOB_TABLE)?,
            alias: alias.clone(),
        },
        columns: vec![Col {
            alias,
            column: ident("id")?,
        }],
        filter: Cond::In {
            col: state,
            values: states
                .iter()
                .map(|s| Value::Text((*s).to_owned()))
                .collect(),
            negated: false,
        },
        order: vec![],
        limit: Some(1),
        offset: None,
    };
    let rows = db
        .select(&select)
        .await
        .map_err(InstallError::db("reading the tenant's delete jobs"))?;
    Ok(!rows.is_empty())
}

/// Before `tenant`'s data step, one try: its phase key held shared (not taken while a job moves
/// into the phase that relies on computed values), then its jobs read. A tenant not `held` is not
/// ready while it has a job checking or deleting its records; a held tenant always is: its
/// `checking` jobs are refused and the step runs. `true`: ready, the key held until [`leave`];
/// `false`: not ready, the key released, nothing of the tenant changed (the walk tries it again
/// later, [`crate::Executor`]'s one wait for the run).
///
/// # Errors
/// `ZN-M080` (the key released).
pub(crate) async fn try_enter(
    m: &Migrator,
    db: &Db,
    tenant: TenantId,
    held: bool,
    waits: &mut CascadeWaits,
) -> Result<bool, InstallError> {
    let taken = m
        .try_phase_shared(tenant)
        .await
        .map_err(InstallError::db("taking the tenant's delete phase key"))?;
    if !taken {
        return Ok(false);
    }
    let checked = if held {
        match has_job(db, tenant, &[CHECKING]).await {
            Ok(true) => refuse(db, tenant, &[CHECKING], None).await.map(|n| {
                waits.refused(n);
                true
            }),
            Ok(false) => Ok(true),
            Err(e) => Err(e),
        }
    } else {
        has_job(db, tenant, &PHASE).await.map(|found| !found)
    };
    match checked {
        Ok(true) => Ok(true),
        Ok(false) => leave(m, tenant).await.map(|()| false),
        Err(e) => {
            leave_quietly(m, tenant).await;
            Err(e)
        }
    }
}

/// Releases `tenant`'s phase key after its data step, its release or its hold.
///
/// # Errors
/// `ZN-M079` when this session did not hold it; `ZN-M080`.
pub(crate) async fn leave(m: &Migrator, tenant: TenantId) -> Result<(), InstallError> {
    let held = m
        .unlock_phase_shared(tenant)
        .await
        .map_err(InstallError::db("releasing the tenant's delete phase key"))?;
    if held {
        Ok(())
    } else {
        Err(InstallError::Record(format!(
            "tenant {}'s delete phase key was not held by this backend at its release",
            tenant.0
        )))
    }
}

/// [`leave`] on a path that already failed, logged when it fails too.
pub(crate) async fn leave_quietly(m: &Migrator, tenant: TenantId) {
    if let Err(error) = leave(m, tenant).await {
        tracing::warn!(tenant = tenant.0, %error, "the tenant's delete phase key was not released cleanly");
    }
}

// ── what the waits cost | rule 20 (review of #768) ──

/// What a run's waits for delete jobs cost (rule 20), on its [`crate::Outcome`] and in `zn migrate
/// --json`: the time spent waiting, in both halves, and the jobs it refused (a held tenant's jobs
/// that deleted nothing yet).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CascadeWaits {
    /// Milliseconds spent waiting for delete jobs: the schema half's drains and the data half's
    /// wait for the tenants passed over.
    pub waited_ms: u64,
    /// Delete jobs refused with `ZN-M096`.
    pub refused: u64,
}

impl CascadeWaits {
    pub(crate) fn wait(&mut self, d: Duration) {
        let ms = u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        self.waited_ms = self.waited_ms.saturating_add(ms);
    }

    pub(crate) fn refused(&mut self, n: usize) {
        let n = u64::try_from(n).unwrap_or(u64::MAX);
        self.refused = self.refused.saturating_add(n);
    }

    /// Both together.
    #[must_use]
    pub fn and(self, other: Self) -> Self {
        Self {
            waited_ms: self.waited_ms.saturating_add(other.waited_ms),
            refused: self.refused.saturating_add(other.refused),
        }
    }
}

// ── a contract refused for the tenants a walk would pass over | review of #768 ──

/// The tenants of `run` with a live delete job (any state but done or refused) of any of `tables`
/// (the installed ones): the tenants the walk may pass over, which refuse a contract asked for
/// (`ZN-M091`). A job checking or deleting relies on the tenant's data, and a job in any live state
/// holds records a reference the tenant's logic sets may meet (docs/decisions.md 2.2 "The install's
/// own references"), so the listing alone answers: one listing per [`MAX_CASCADE_LIMIT`] tenants
/// with a live job of each slice of 1,000 tables (none without installed tables), no read per
/// tenant.
///
/// # Errors
/// `ZN-M080`.
pub(crate) async fn passed_over(
    db: &Db,
    tables: &[String],
    run: &[TenantId],
) -> Result<Vec<TenantId>, InstallError> {
    jobs_found(db, tables, run, Found::LIVE)
        .await
        .map(|found| found.tenants)
}

// ── the contract lock: no job enters checking while a contract runs | review of #768 ──

/// What every contract checks again under the contract lock (asked for, or the pending release's
/// that a new target runs first): the run's tenants (`run`) with a job checking or deleting their
/// records, over `tables`, or with a live job in any state when the contract was asked for
/// (`asked`, [`passed_over`]), how long it waits for the lock (`ZN_INSTALL_CASCADE_WAIT_MS`), and
/// whether it is the pending release's contract a new target runs first (`new_target`, which the
/// refusal says).
pub(crate) struct ContractCheck<'a> {
    pub(crate) db: &'a Db,
    pub(crate) tables: Vec<String>,
    pub(crate) run: &'a [TenantId],
    pub(crate) wait: Duration,
    pub(crate) new_target: bool,
    pub(crate) asked: bool,
}

/// Right before the contract of `release`: [`zn_sql::cascade::CONTRACT_LOCK`] taken exclusive on
/// `m` (tried, polled like the drain up to the check's wait), so no delete job moves into
/// `checking` until [`unlock_contract`], then the check of the run's tenants read again under it.
/// For the pending release's contract a new target runs first ([`ContractCheck::new_target`]),
/// tenants found are waited for (#793): the lock freed, then taken, listed and freed again, polled
/// like the drain, until none is found or the same wait runs out, so one tenant's delete job that
/// ends within it no longer refuses the deploy. It waits only while a job found is not `blocked`:
/// when every one is (waiting for an outside referrer to go) it refuses at once. A contract asked
/// for looks for jobs in every live state ([`ContractCheck::asked`], [`passed_over`]).
/// A contract asked for refuses at once (running without `--contract` is its way out). One wait point: the time spent, from the first try, goes
/// on `waits` (the run's schema half's) on every path, and a refusal reports them all (#793).
/// `Ok`: held, the contract may run. A refusal leaves the lock free.
///
/// # Errors
/// `ZN-M091` naming the release: past the wait while a move into `checking` holds the lock shared
/// (the tenants of the last check named, none before one), or naming the tenants with such a job
/// under it; `ZN-M080`.
pub(crate) async fn lock_contract(
    m: &Migrator,
    check: &ContractCheck<'_>,
    release: i64,
    waits: &mut CascadeWaits,
) -> Result<(), InstallError> {
    let began = Instant::now();
    let held = hold_contract(m, check, release, began + check.wait).await;
    waits.wait(began.elapsed());
    held.map_err(|e| e.with_waits(*waits))
}

/// [`lock_contract`]'s body, timed by it.
async fn hold_contract(
    m: &Migrator,
    check: &ContractCheck<'_>,
    release: i64,
    deadline: Instant,
) -> Result<(), InstallError> {
    let refused = |found: &[TenantId]| InstallError::ContractJobs {
        release: Some(release),
        tenants: found.iter().map(|t| t.0).collect(),
        new_target: check.new_target,
        waited_ms: 0,
    };
    let (start, mut logged) = (Instant::now(), None::<Instant>);
    let mut poll = Poll::default();
    let mut found = Vec::new();
    loop {
        if !take_contract(m, deadline).await? {
            return Err(refused(&found));
        }
        let moving;
        let states = match (check.asked, check.new_target) {
            (false, _) => Found::PHASE,
            // Refused at once whatever the states: the listing alone answers.
            (true, false) => Found::LIVE,
            (true, true) => Found::LIVE_MOVING,
        };
        (found, moving) = match jobs_found(check.db, &check.tables, check.run, states).await {
            Ok(Found { tenants, moving }) => (tenants, moving),
            Err(e) => {
                unlock_contract_quietly(m).await;
                return Err(e);
            }
        };
        if found.is_empty() {
            return Ok(());
        }
        unlock_contract(m).await?;
        let now = Instant::now();
        // A blocked job waits for an outside referrer to go, which no wait here brings: with no
        // job found checking or deleting, the run is refused at once (#793).
        if !check.new_target || !moving || now >= deadline {
            return Err(refused(&found));
        }
        let due = logged.map_or(start + LOG_FIRST, |at| at + LOG_EVERY);
        if now >= due {
            logged = Some(now);
            tracing::warn!(
                release,
                tenants = found.len(),
                first = found.first().map_or(0, |t| t.0),
                waited_ms = now.duration_since(start).as_millis(),
                "waiting for delete jobs before the contract a new target runs first"
            );
        }
        tokio::time::sleep(poll.pause(deadline - now)).await;
    }
}

/// The lock tried until `deadline`: `true` when taken.
async fn take_contract(m: &Migrator, deadline: Instant) -> Result<bool, InstallError> {
    let failed = || InstallError::db("taking the contract lock");
    let mut poll = Poll::default();
    loop {
        if m.try_contract_lock().await.map_err(failed())? {
            return Ok(true);
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(false);
        }
        tokio::time::sleep(poll.pause(deadline - now)).await;
    }
}

/// Releases the contract lock after the contract, or after a step of it failed.
///
/// # Errors
/// `ZN-M080`; `ZN-M079` when this connection did not hold it.
pub(crate) async fn unlock_contract(m: &Migrator) -> Result<(), InstallError> {
    let held = m
        .unlock_contract()
        .await
        .map_err(InstallError::db("releasing the contract lock"))?;
    if held {
        Ok(())
    } else {
        Err(InstallError::Record(
            "the contract lock was not held by this backend at its release".to_owned(),
        ))
    }
}

/// [`unlock_contract`] on a path that already failed, logged when it fails too.
pub(crate) async fn unlock_contract_quietly(m: &Migrator) {
    if let Err(error) = unlock_contract(m).await {
        tracing::warn!(%error, "the contract lock was not released cleanly");
    }
}

// ── a contract waits only while a job it finds can end | review of #796 ──

/// What [`jobs_found`] found: the tenants with a job in the states asked, and whether any of them
/// has one that is not `blocked` (one that ends without anyone's help).
struct Found {
    tenants: Vec<TenantId>,
    moving: bool,
}

/// Which jobs [`jobs_found`] looks for: in which states, and whether it tells a moving one from a
/// blocked one (a read per tenant listed) when the states alone are the listing's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct States {
    states: &'static [&'static str],
    moving: bool,
}

impl Found {
    /// Jobs checking, deleting or blocked: they rely on the tenant's data.
    const PHASE: States = States {
        states: &PHASE,
        moving: true,
    };
    /// Live jobs in any state, the listing alone (a contract asked for refuses them all at once).
    const LIVE: States = States {
        states: &LIVE,
        moving: false,
    };
    /// Live jobs in any state, each tenant read for whether one moves (a new target's contract
    /// that was also asked for waits for those).
    const LIVE_MOVING: States = States {
        states: &LIVE,
        moving: true,
    };
}

/// The listing of tenants with a live job, then, unless the listing alone answers (`states` the
/// listing's own without telling moving jobs), one read per tenant of `run` listed, telling a job
/// in `states` that moves from one blocked ([`phase_state`]).
///
/// # Errors
/// `ZN-M080`.
async fn jobs_found(
    db: &Db,
    tables: &[String],
    run: &[TenantId],
    states: States,
) -> Result<Found, InstallError> {
    let among: HashSet<TenantId> = run.iter().copied().collect();
    let listed = db
        .cascade_pages(tables, MAX_CASCADE_LIMIT, |t| among.contains(&t))
        .await
        .map_err(InstallError::db(
            "listing the tenants with live delete jobs before a contract (zn_cascade_tenants)",
        ))?;
    let mut found = Found {
        tenants: Vec::new(),
        moving: false,
    };
    if !states.moving && states.states == LIVE.as_slice() {
        found.tenants = listed;
        return Ok(found);
    }
    for tenant in listed {
        if let Some(moving) = phase_state(db, tenant, states.states).await? {
            found.tenants.push(tenant);
            found.moving |= moving;
        }
    }
    Ok(found)
}

/// Whether `tenant` has a job in `states` (of [`LIVE`]), and if so whether one of them is not
/// blocked (`Some(true)`) or every one is blocked (`Some(false)`): one statement that sets the
/// tenant itself, its jobs' states in descending order, so every other live state comes before
/// [`BLOCKED`] (lowercase ASCII words, so in every collation), one row at most.
async fn phase_state(
    db: &Db,
    tenant: TenantId,
    states: &[&str],
) -> Result<Option<bool>, InstallError> {
    let ident = |name: &str| {
        zn_sql::Ident::new(name).map_err(|e| InstallError::Record(format!("{name}: {e}")))
    };
    let alias = ident("c")?;
    let state = Col {
        alias: alias.clone(),
        column: ident("state")?,
    };
    let select = Select {
        tenant,
        from: TableRef {
            table: ident(JOB_TABLE)?,
            alias,
        },
        columns: vec![state.clone()],
        filter: Cond::In {
            col: state.clone(),
            values: states
                .iter()
                .map(|s| Value::Text((*s).to_owned()))
                .collect(),
            negated: false,
        },
        order: vec![OrderBy {
            col: state,
            dir: Dir::Desc,
            nulls_first: false,
        }],
        limit: Some(1),
        offset: None,
    };
    let rows = db
        .select(&select)
        .await
        .map_err(InstallError::db("reading the tenant's delete jobs"))?;
    match rows.first().map(|row| row.first()) {
        None => Ok(None),
        Some(Some(Some(Value::Text(first)))) => Ok(Some(first != BLOCKED)),
        Some(_) => Err(InstallError::Record(
            "a delete job's state is not text".to_owned(),
        )),
    }
}

// ── a tenant passed over for its own references waits for their targets | review of #832 ──

/// Whether any of `checked` (the targets a write of `tenant` met, [`InstallError::Frozen`]) is still
/// being deleted: a work row of its table and one of its ids exists, whatever the job's state. One
/// statement that sets the tenant itself, one row at most, and nothing else: the walk sends only
/// this for such a tenant on each poll until it answers `false`, never its data step, and never
/// takes its phase key meanwhile (docs/decisions.md 5 "The data half").
///
/// # Errors
/// `ZN-M080`.
pub(crate) async fn still_frozen(
    db: &Db,
    tenant: TenantId,
    checked: &[zn_logic::effects::Checked],
) -> Result<bool, InstallError> {
    let ident = |name: &str| {
        zn_sql::Ident::new(name).map_err(|e| InstallError::Record(format!("{name}: {e}")))
    };
    let alias = ident("w")?;
    let column = |name: &str| -> Result<Col, InstallError> {
        Ok(Col {
            alias: alias.clone(),
            column: ident(name)?,
        })
    };
    let mut any = Vec::with_capacity(checked.len());
    for c in checked.iter().filter(|c| !c.ids.is_empty()) {
        any.push(Cond::And(vec![
            Cond::Cmp {
                col: column("model")?,
                op: CmpOp::Eq,
                value: Value::Text(c.table.as_str().to_owned()),
            },
            Cond::In {
                col: column("id")?,
                values: c.ids.iter().copied().map(Value::Int).collect(),
                negated: false,
            },
        ]));
    }
    if any.is_empty() {
        return Ok(false);
    }
    let select = Select {
        tenant,
        from: TableRef {
            table: ident(WORK_TABLE)?,
            alias: alias.clone(),
        },
        columns: vec![column("id")?],
        filter: Cond::Or(any),
        order: vec![],
        limit: Some(1),
        offset: None,
    };
    let rows = db.select(&select).await.map_err(InstallError::db(
        "reading whether the records a tenant's references met are still being deleted",
    ))?;
    Ok(!rows.is_empty())
}

// ── the edge key per run of trigger steps | cascade part 3b step 1b ──

/// The runs of adjacent positions among `positions` (ascending), each its first and last: `0, 1, 3`
/// is `(0, 1), (3, 3)`. Empty for none.
fn runs(positions: impl IntoIterator<Item = usize>) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for i in positions {
        match out.last_mut() {
            Some((_, last)) if last.checked_add(1) == Some(i) => *last = i,
            _ => out.push((i, i)),
        }
    }
    out
}

// ── one poll of the walk's tenants passed over | review of #832 ──

/// A tenant passed over by the walk, with the targets its references met when it was frozen
/// (`None`: its own delete job relies on its data, or its phase key was busy).
pub(crate) type Waiting = (TenantId, Option<Vec<zn_logic::effects::Checked>>);

/// One poll of the walk ([`crate::Executor`]'s walk) over `waiting`: each frozen tenant one probe
/// ([`still_frozen`]), kept while it is still frozen; the tenants to visit again (every one not
/// frozen, at no statement, and every frozen one whose targets went), in order.
///
/// # Errors
/// `ZN-M080` from a probe.
pub(crate) async fn revisit(
    db: &Db,
    waiting: Vec<Waiting>,
) -> Result<(Vec<Waiting>, Vec<TenantId>), InstallError> {
    let (mut still, mut visit) = (Vec::new(), Vec::new());
    for (tenant, frozen) in waiting {
        match &frozen {
            Some(checked) if still_frozen(db, tenant, checked).await? => {
                still.push((tenant, frozen));
            }
            _ => visit.push(tenant),
        }
    }
    Ok((still, visit))
}

#[cfg(test)]
mod tests;
