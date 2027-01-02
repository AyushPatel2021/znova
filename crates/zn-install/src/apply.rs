//! The schema half of an install or upgrade, once per database, on the owner connection under the
//! migration advisory lock (`docs/decisions.md` section 5).
//!
//! 1. The newest settled release is the installed state (none on a fresh database). A target equal to
//!    its target plans nothing and records nothing. A release still `expanding` (a run that stopped
//!    part way) is resumed only toward its own target (`ZN-M086`), since ops already in place are
//!    skipped by name and a different target could bind to them; it runs the steps it recorded
//!    ([`crate::steps`]), whatever this planner would plan. A target that drops an installed
//!    module (`ZN-M084`) or lowers a version alongside raised ones (`ZN-M085`) is refused unless
//!    [`Gate::downgrade`]; the release directly before the settled one, until its contract runs, is an
//!    older release starting during a rolling deploy, which plans nothing, and one further back is
//!    refused (`ZN-M085`). On a database a newer zn migrated ([`Gate::newer`]) the installed target
//!    plans nothing either, and any other is `ZN-M114` ([`crate::stand`]).
//! 2. The plan from the installed state to the target is refused for a dev build on a database not
//!    flagged `dev` (`ZN-M070`), and above the risk applied without approval unless that exact plan
//!    (its SHA-256) was approved (`ZN-M071`).
//! 3. A contract still pending from the newest release runs first: the release before the current one
//!    has stopped by the time a newer one is applied. It runs the steps that release recorded. One
//!    an older framework recorded has none: it is planned again from the release before and its own
//!    target, and must hash to the plan it recorded (`ZN-M079`, or `ZN-M086` for one resumed).
//! 4. The expand steps run op by op, each skipped when already in place, each retried while its table
//!    locks are busy (`55P03`) or it lost a deadlock (`40P01`). The release is recorded `expanding`
//!    before the first step and becomes `expanded` once every step is in place; a run that stopped
//!    part way resumes on the next run. When asked, the contract steps run and it becomes
//!    `contracted`.
//! 5. A plan that makes columns nullable (`DROP NOT NULL`) records them in `zn_relaxed_column`
//!    before the expand steps and then waits [`Gate::relax_wait`] (`ZN_RELAX_WAIT_MS`), or the
//!    stored G when it is longer, from the record's commit on the database's clock, so every server
//!    still running the release before reads them before the constraint goes; it is refused
//!    (`ZN-M162`) while the newest release was not recorded by a framework that keeps that view
//!    (`zn_relaxed_mark`), or while a server of a framework without it is connected. With
//!    [`Gate::contract`] (no older release serves) it neither waits nor refuses. A contract forgets
//!    the columns of its release and older ones; a run marks the newest release with its G when the
//!    mark says otherwise, in its finish statement when it has one (docs/decisions.md section 3 "A
//!    field made optional during a rolling deploy").

use std::collections::BTreeSet;
use std::time::Duration;

use zn_engine::manifest::Manifest;
use zn_schema::{
    Bridges, CatalogChange, Held, Ids, Loose, PathIndex, Phase, Plan, PlanInput, Retired, Risk,
    Step,
};
use zn_sql::DbError;
use zn_sql::control::{
    DEV, Mark, Migrator, NewRelease, RelaxedColumn, Release, ReleasePhase, Seen,
};
use zn_sql::ddl::{AppRole, DdlOp, IndexFilter, PartialIndex};

use crate::bridges::{self, Recorded};
use crate::bundle::sha256_hex;
use crate::error::{InstallError, RelaxCause};
use crate::release::State;
use crate::stand::{self, AsIs, Asked};
use crate::steps::{self, NotRecorded};

/// SQLSTATEs after which a DDL step is tried again: `lock_not_available` (`55P03`, a table lock was
/// not granted within `lock_timeout`) and `deadlock_detected` (`40P01`, the server cancelled the step
/// to break a lock cycle with another session). Either way the step is safe to try again: a
/// transactional step rolled back, and an index built concurrently that stopped part way is left
/// `INVALID`, which the migrator's next try finds, drops and builds again.
pub const RETRIED: [&str; 2] = ["55P03", "40P01"];

/// How often a step whose table locks were busy, or that lost a deadlock, is tried again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retry {
    /// Tries in all, at least one.
    pub attempts: u32,
    /// The wait after the first failed try; doubled after each, up to `max_delay`.
    pub first_delay: Duration,
    pub max_delay: Duration,
}

impl Retry {
    /// The first try and five retries (`docs/decisions.md` section 8: DDL waits 3 s for its locks
    /// and retries with jitter, since a long wait in the lock queue blocks every reader behind it),
    /// like the framework-migration runner.
    pub const DEFAULT: Self = Self {
        attempts: 6,
        first_delay: Duration::from_millis(250),
        max_delay: Duration::from_secs(5),
    };

    /// The wait after failed try number `n` (from 0).
    #[must_use]
    pub fn delay(&self, n: u32) -> Duration {
        self.first_delay
            .saturating_mul(2u32.saturating_pow(n))
            .min(self.max_delay)
    }

    /// Whether failed try number `tried` (from 0) is tried again: tries are left and `error` is a
    /// busy lock or a lost deadlock ([`RETRIED`]).
    #[must_use]
    pub fn again(&self, tried: u32, error: &DbError) -> bool {
        tried.saturating_add(1) < self.attempts
            && error.sqlstate().is_some_and(|s| RETRIED.contains(&s))
    }

    /// The wait to sleep after failed try number `n` (from 0): [`Retry::delay`] spread with equal
    /// jitter, half of it plus a uniform share of the other half, so processes that failed together
    /// do not retry together and the pause never collapses to nothing. Every runner of DDL, data
    /// steps and framework migrations sleeps this.
    #[must_use]
    pub fn wait(&self, n: u32) -> Duration {
        let delay = self.delay(n);
        let half = delay / 2;
        half + zn_sql::db::jitter(delay.saturating_sub(half))
    }

    /// The most tries of a step that cannot run in a transaction (a concurrent index build or drop,
    /// a concurrent detach, its `FINALIZE`; docs/decisions.md 5 "Concurrent steps wait longer"):
    /// each try may wait the whole concurrent lock wait (`ZN_INSTALL_CONCURRENT_LOCK_MS`), so a
    /// snapshot stuck past it holds the migration lock at most twice that, never six times.
    pub const CONCURRENT_ATTEMPTS: u32 = 2;

    /// This policy for one step: at most [`Retry::CONCURRENT_ATTEMPTS`] tries when `concurrent`
    /// (the step cannot run in a transaction; the server's framework runner asks this for the step
    /// of an entry that failed, `Migrator::apply_marked`), else as it is.
    #[must_use]
    pub fn for_step(self, concurrent: bool) -> Self {
        if concurrent {
            Self {
                attempts: self.attempts.min(Self::CONCURRENT_ATTEMPTS),
                ..self
            }
        } else {
            self
        }
    }
}

/// What the schema half did.
#[derive(Debug, Clone, PartialEq)]
pub struct Schema {
    /// The installed state after this run.
    pub state: State,
    pub dev: bool,
    /// The plan from the previous state; empty when the target was already installed.
    pub plan: Plan,
    pub plan_sha256: String,
    /// The release recorded by this run, if any.
    pub release: Option<i64>,
    /// The release whose contract steps ran in this run, if any.
    pub contracted: Option<i64>,
    /// Ops that ran (ops already in place are skipped).
    pub ran: usize,
    /// The target serves as it is, with nothing planned or applied and the per-tenant steps skipped:
    /// the release before the installed one (a rolling deploy restarting an older process), the
    /// settled one beside a release that stopped part way, or the installed one on a newer database.
    pub as_is: Option<AsIs>,
    /// The release serving after this run built the installed numbered fields' unique indexes
    /// (docs/decisions.md 7.17 part 4): until one does, a tenant held for repeated numbers stays held.
    /// A release this run recorded builds them; a resumed one did as it recorded.
    pub numbered: bool,
    /// The repeats that kept this run from building the numbered fields' unique indexes, counted
    /// before the build while tenants held for them are among the run's ([`Gate::numbers_held`]):
    /// the run planned without the builds and recorded no release for them (docs/decisions.md 7.17
    /// part 4).
    pub repeats: Option<Repeats>,
    /// What the waits for delete jobs cost in the schema half.
    pub cascade: crate::cascade::CascadeWaits,
    /// The bridges of the target that wait, with what the database keeps of them, as the release the
    /// target serves recorded them (docs/decisions.md 5 "A held bridge").
    pub waiting: Vec<Held>,
}

/// The tenants whose rows repeat the numbers of a numbered field, each with how many, by tenant id
/// (docs/decisions.md 7.17 part 4); never a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repeats {
    /// The field, as its build step names it (`model.field`).
    pub field: String,
    pub tenants: Vec<(i64, u64)>,
}

/// The approval rules and the shape of the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gate {
    /// The highest risk applied without approval.
    pub allowed: Risk,
    /// The SHA-256 of a plan a human approved (`Plan` scripts, see [`plan_sha256`]).
    pub approved: Option<String>,
    /// Run the contract steps right after the expand steps (no older release is running).
    pub contract: bool,
    /// Accept a target that drops an installed module or lowers its version.
    pub downgrade: bool,
    pub retry: Retry,
    /// Tenants held for repeated numbers (`ZN-H819`, released or not): the run's, and every other
    /// one while the settled release did not build the numbered fields' indexes. While any is, a run
    /// whose only change is those builds counts the repeats first and, while they last, plans
    /// without the builds (docs/decisions.md 7.17 part 4).
    pub numbers_held: Vec<i64>,
    /// How long the run waits after recording the columns it makes nullable, before the expand
    /// steps drop their `NOT NULL` (`ZN_RELAX_WAIT_MS`, [`crate::RELAX_WAIT`] by default).
    pub relax_wait: Duration,
    /// What that wait sleeps on ([`RelaxSleep`]): a test switch, only in builds with the feature
    /// `test-clock`.
    #[cfg(feature = "test-clock")]
    pub relax_sleep: RelaxSleep,
    /// The statement limit of the run's owner reads (`ZN_PARTITION_STATEMENT_MS`): it bounds each
    /// tenant's count of the numbers a numbered field's unique index refuses (`ZN-H819`).
    pub statement: zn_sql::partition::StatementLimit,
    /// How long the run waits for delete jobs (`ZN_INSTALL_CASCADE_WAIT_MS`, [`crate::CascadeWait`]).
    pub cascade_wait: Duration,
    /// The key of the run's target (`crate::sync::key`), recorded on a release the run makes: a
    /// tenant whose finished target holds it is not behind that release (#849).
    pub sync_key: String,
    /// The framework migrations the ledger holds and this binary does not know: a newer zn migrated
    /// (docs/decisions.md 5 "An older binary on a newer database"). Then only a downgrade plans, it
    /// keeps the path indexes it does not want, and no contract runs.
    pub newer: Vec<String>,
    /// The run's own release still expanding, which its second pass finishes without the numbered
    /// builds: on a newer database any other is the newer zn's to finish.
    pub resumes: Option<i64>,
}

impl Gate {
    fn asked(&self) -> Asked<'_> {
        Asked {
            newer: &self.newer,
            downgrade: self.downgrade,
            resumes: self.resumes,
        }
    }
}

/// The SHA-256 a human approves: of the expand script, a newline and the contract script.
#[must_use]
pub fn plan_sha256(plan: &Plan) -> String {
    let text = format!(
        "{}\n{}",
        plan.script(Phase::Expand),
        plan.script(Phase::Contract)
    );
    sha256_hex(text.as_bytes())
}

/// The recorded releases a run starts from.
#[derive(Debug)]
pub(crate) struct Releases {
    /// The newest release whose expand steps all ran, and its state (empty on a fresh database).
    pub settled: Option<Release>,
    pub state: State,
    /// The state of the release before `settled`, which its contract is planned from when it
    /// recorded no steps.
    pub before: State,
    /// What `settled` recorded of its bridges and loose columns, and the release before it.
    pub kept: Recorded,
    pub kept_before: Recorded,
    /// Whether a release was recorded before `settled`: without one `before` is the empty state.
    pub has_before: bool,
    /// A release whose expand steps stopped part way.
    pub expanding: Option<Expanding>,
    /// Which of these releases a framework recorded that builds the installed numbered fields'
    /// indexes ([`Release::numbered_indexes`], 7.17 part 4, #573).
    pub numbered: RecordedBy,
    /// Which of these releases a framework recorded whose module ids are generated always
    /// ([`Release::ids_always`], decisions 5 "Ids generated always", #754).
    pub ids: RecordedBy,
}

/// A release whose expand steps stopped part way, as it was recorded.
#[derive(Debug, Clone)]
pub(crate) struct Expanding {
    pub id: i64,
    /// Its plan's SHA-256.
    pub sha: String,
    /// The state once its steps ran.
    pub state: State,
    /// Its plan's steps as stored ([`Release::steps`]).
    pub steps: Option<serde_json::Value>,
    /// What it recorded of its bridges and loose columns.
    pub kept: Recorded,
}

/// A flag of each release a run starts from ([`Release::numbered_indexes`],
/// [`Release::ids_always`]); `false` for one that does not exist (it installed nothing, so there
/// is nothing to build or flip).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct RecordedBy {
    pub settled: bool,
    pub before: bool,
    pub expanding: bool,
}

/// The newest releases: the one in progress, if any, and the settled ones before it.
pub(crate) async fn releases(m: &Migrator) -> Result<Releases, InstallError> {
    let latest = m
        .latest_releases(3)
        .await
        .map_err(InstallError::db("reading the schema release"))?;
    from_rows(latest)
}

/// The recorded releases of `latest` (the newest three, newest first), as [`releases`] reads them;
/// also what a server start reads without migrating ([`crate::fit`]).
pub(crate) fn from_rows(latest: Vec<Release>) -> Result<Releases, InstallError> {
    let mut latest = latest.into_iter().peekable();
    let (mut numbered, mut ids) = (RecordedBy::default(), RecordedBy::default());
    let expanding = match latest.next_if(|r| r.phase == ReleasePhase::Expanding) {
        Some(r) => {
            numbered.expanding = r.numbered_indexes;
            ids.expanding = r.ids_always;
            Some(Expanding {
                kept: Recorded::of(&r)?,
                id: r.id,
                sha: r.plan_sha256,
                state: State::from_json(r.state)?,
                steps: r.steps,
            })
        }
        None => None,
    };
    let settled = latest.next();
    let (mut kept, mut kept_before) = (Recorded::default(), Recorded::default());
    let state = match &settled {
        Some(r) => {
            numbered.settled = r.numbered_indexes;
            ids.settled = r.ids_always;
            kept = Recorded::of(r)?;
            State::from_json(r.state.clone())?
        }
        None => State::default(),
    };
    let has_before = latest.peek().is_some();
    let before = match latest.next() {
        Some(r) => {
            numbered.before = r.numbered_indexes;
            ids.before = r.ids_always;
            kept_before = Recorded::of(&r)?;
            State::from_json(r.state)?
        }
        None => State::default(),
    };
    Ok(Releases {
        settled,
        state,
        before,
        kept,
        kept_before,
        has_before,
        expanding,
        numbered,
        ids,
    })
}

/// How the target's module versions compare with the installed ones.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Versions {
    pub removed: Vec<String>,
    pub lower: Vec<String>,
    pub higher: Vec<String>,
}

impl Versions {
    /// Every difference lowers a version: an older release of the installed modules.
    pub fn only_lower(&self) -> bool {
        self.removed.is_empty() && self.higher.is_empty() && !self.lower.is_empty()
    }
}

fn semver(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.split(['-', '+']).next()?;
    let mut parts = core.split('.').map(str::parse::<u64>);
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(Ok(a)), Some(Ok(b)), Some(Ok(c)), None) => Some((a, b, c)),
        _ => None,
    }
}

pub(crate) fn versions(installed: &[Manifest], target: &[Manifest]) -> Versions {
    let mut out = Versions::default();
    for old in installed {
        let name = &old.module.name;
        match target.iter().find(|m| &m.module.name == name) {
            None => out.removed.push(name.clone()),
            Some(new) => match (semver(&old.module.version), semver(&new.module.version)) {
                (Some(a), Some(b)) if b < a => out.lower.push(name.clone()),
                (Some(a), Some(b)) if b > a => out.higher.push(name.clone()),
                _ => {}
            },
        }
    }
    out
}

/// Plans and applies the schema for `target` under the lock `m` holds. No contract step runs while
/// a tenant is held when the run starts (`holds`; [`crate::hold::ContractHolds`]), since a held
/// tenant has not finished the data steps of the release the contract would close; the tenants
/// held outside the run are read only once the plan shows the run would contract.
pub(crate) async fn schema(
    m: &Migrator,
    (target, retired, app_role): (&[Manifest], &Retired, &AppRole),
    gate: &Gate,
    holds: &mut crate::hold::ContractHolds<'_>,
) -> Result<Schema, InstallError> {
    let dev = m
        .has_flag(DEV)
        .await
        .map_err(InstallError::db("reading the dev flag"))?;
    let (r, mark) = releases_marked(m).await?;
    let (newest, view) = (newest(&r), View::new(gate, mark));
    let state = r.state.clone();
    let mut out = Schema {
        state: state.clone(),
        dev,
        plan: empty_plan(),
        plan_sha256: String::new(),
        release: None,
        contracted: None,
        ran: 0,
        as_is: None,
        numbered: r.numbered.settled,
        repeats: None,
        cascade: crate::cascade::CascadeWaits::default(),
        waiting: r.waiting(target, false),
    };
    out.as_is = stand::answer(&r, target, gate.asked())?;
    if let Some(as_is) = out.as_is {
        out.waiting = r.waiting(target, as_is == AsIs::OneBehind);
        return served(m, out, (newest, &r, &view), gate).await;
    }
    list_loose(m, newest, &r.kept.loose).await?;
    let (plan, sha, repeats) =
        planned(m, &r, (target, retired, app_role), gate, holds.known()).await?;
    let pending = r
        .settled
        .as_ref()
        .filter(|s| s.phase == ReleasePhase::Expanded);
    // A run whose only change is its own work waits for the tenants behind the pending release,
    // which its contract would refuse for before its walk could move them (#849).
    let (plan, sha, mut listed) =
        behind_first(holds.db(), (&r, target, gate), pending, (plan, sha)).await?;
    out.repeats = repeats;
    out.plan = plan.clone();
    out.plan_sha256.clone_from(&sha);
    // An unchanged target still changes with work of its own ([`changes_alone`]).
    let changed = r.expanding.is_some()
        || r.settled.is_none()
        || state.target != target
        || changes_alone(&plan);
    if changed {
        admit(m, &plan, &sha, dev, (newest, &r, &view), gate).await?;
    }
    // Every held tenant holds back a contract, the ones outside a run for some tenants too (#672):
    // read only when this run would contract (the pending release's, or its own when asked).
    let contracts = (pending.is_some() && (changed || gate.contract)) || (changed && gate.contract);
    // `ZN-M091` names them only when a new release would contract the pending one first (#698).
    let (held, blocked) = holds.when(contracts, pending.is_some() && changed).await?;
    if let Some(release) = pending
        && changed
        && !held.is_empty()
    {
        // A new release contracts the one before first; that waits for the held tenants.
        return Err(InstallError::ContractHeld {
            release: release.id,
            tenants: held,
        });
    }
    if let Some(release) = pending
        && (changed || gate.contract)
        && !blocked
    {
        // Never past a tenant that has not finished its data steps, in the run or not (#849).
        // Only a new target runs the pending contract first; the installed target's own work
        // (asked to contract) runs it because it was asked for.
        let new_target = changed && state.target != target;
        refuse_behind(holds, release.id, new_target, listed.take()).await?;
        let previous = to_contract(&r, release, app_role)?;
        // Under the contract lock on every path (review of #768, lead FINAL): asked for, or run
        // first by a new target, whose expand needs it (one release expanded at a time), so a
        // live job refuses the whole run there, nothing changed and the release still expanded.
        let check = contract_check(holds, &state, None, gate, changed);
        let waits = &mut out.cascade;
        out.ran += locked(m, &check, release.id, &previous, gate, waits).await?;
        // Forgotten first: once its contract steps ran, no server of the release before serves.
        forget_relaxed(m, release.id, &r.kept.loose).await?;
        out.contracted = Some(release.id);
        if !changed {
            // The run's finish, and the mark in the same statement.
            finish(m, release.id, ReleasePhase::Contracted, newest, &view).await?;
            return Ok(out);
        }
        set_phase(m, release.id, ReleasePhase::Contracted).await?;
    }
    if !changed {
        return marked(m, out, newest, &view).await;
    }
    // A foreign key into a table a live delete job may delete from waits for the job, before the
    // release is recorded (docs/decisions.md 5 "The install waits for delete jobs").
    let modules = r.kept.modules(&state, target);
    // The ones that waited before this run, and the ones that wait now: their references hold.
    let waiting: Vec<&Held> = r.kept.held().iter().chain(modules.held()).collect();
    let (db, waits) = (holds.db(), &mut out.cascade);
    let edges = prechecked(m, &plan, (&state, &waiting), db, gate, waits).await?;
    let (id, next, loose) = if let Some(e) = &r.expanding {
        // The state it recorded, never one this planner would make.
        out.waiting = e.kept.modules(&e.state, target).held().to_vec();
        (e.id, e.state.clone(), e.kept.loose.as_slice())
    } else {
        let installed = modules.installed_after();
        let next = state.next(target, installed, retired, &plan.catalog);
        let id = record(m, (&plan, &sha), (&next, modules.held()), gate, &view).await?;
        (id, next, plan.loose.as_slice())
    };
    out.ran += expand(m, &plan, (id, &view), gate, edges, &mut out.cascade).await?;
    (out.release, out.numbered) = (Some(id), r.expanding.is_none() || r.numbered.expanding);
    let own = (gate.contract && !blocked)
        .then(|| contract_check(holds, &state, Some(&next), gate, false));
    close_own(m, (id, &view), (&plan, loose), gate, own.as_ref(), &mut out).await?;
    out.state = next;
    Ok(out)
}

/// The refusals of a changed plan, before anything runs: a dev build on a database not flagged
/// `dev` (`ZN-M070`), a risk above the gate without its approval (`ZN-M071`), and a relax before
/// the view (`ZN-M162`).
async fn admit(
    m: &Migrator,
    plan: &Plan,
    sha: &str,
    dev: bool,
    (newest, r, view): (i64, &Releases, &View),
    gate: &Gate,
) -> Result<(), InstallError> {
    if plan.has_disabled() && !dev {
        return Err(InstallError::DevBuild {
            modules: plan.disabled.clone(),
        });
    }
    if plan.risk() > gate.allowed && gate.approved.as_deref() != Some(sha) {
        return Err(InstallError::Risk {
            risk: plan.risk(),
            allowed: gate.allowed,
            plan_sha256: sha.to_owned(),
        });
    }
    refuse_relax_before_view(m, plan, (newest, r.expanding.is_some()), view, gate).await
}

/// The plan of a run that plans nothing.
#[must_use]
pub fn empty_plan() -> Plan {
    Plan {
        lock_timeout_ms: zn_schema::LOCK_TIMEOUT_MS,
        steps: vec![],
        catalog: vec![],
        warnings: vec![],
        disabled: vec![],
        loose: vec![],
    }
}

fn changes_path_indexes(plan: &Plan) -> bool {
    plan.catalog.iter().any(|c| {
        matches!(
            c,
            CatalogChange::AddPathIndex(_) | CatalogChange::DropPathIndex(_)
        )
    })
}

/// The plan from `state` to `target`, with the path indexes the database holds; `file` fields as
/// handles when `older_files` (a release a framework from before file references recorded,
/// resumed); the installed numbered fields' indexes unless `numbered` (the state's release says
/// they are built, or a release recorded before they were planned is resumed); ids as `ids` says
/// ([`settled_ids`] of the state's release); the bridges judged from what that release recorded of
/// them (`kept`), which also names the loose columns.
pub(crate) fn plan_next(
    (state, kept): (&State, &Recorded),
    target: &[Manifest],
    retired: &Retired,
    app_role: &AppRole,
    (older_files, numbered, keep_path_indexes, ids): (bool, bool, bool, Ids),
) -> Result<Plan, InstallError> {
    let held = state.held_path_indexes()?;
    plan_for(
        (state, kept),
        (target, kept.judged()),
        retired,
        app_role,
        ((Some(&held), None), ids),
        (older_files, numbered, keep_path_indexes),
    )
}

/// The plan the release that recorded `state` made from `before`, planned again as it was recorded,
/// for a release without steps ([`pending_plan`]): with path indexes only when that release
/// recorded them, and only the ones it recorded (docs/decisions.md section 5), its
/// `file` fields as handles when a framework from before file references recorded it (7.8), and
/// the installed numbered fields' indexes only when it built them over a release that had not
/// (`(before, state)` of [`Release::numbered_indexes`]; 7.17 part 4, #573), and its ids as it made
/// them (`ids`: [`recorded_ids`], decisions 5 "Ids generated always"), and its bridges as it took
/// them ([`Recorded::as_planned`]).
fn plan_recorded(
    (before, kept_before): (&State, &Recorded),
    (state, kept): (&State, &Recorded),
    ((numbered_before, numbered_state), ids): ((bool, bool), Ids),
    app_role: &AppRole,
) -> Result<Plan, InstallError> {
    let (held, recorded) = (before.held_path_indexes()?, state.held_path_indexes()?);
    let path_indexes = state.path_indexes.is_some().then_some(&held);
    let numbered = !numbered_state || numbered_before;
    plan_for(
        (before, kept_before),
        (state.target.as_listed(), kept_before.as_planned(kept)),
        &state.retired(),
        app_role,
        ((path_indexes, Some(&recorded)), ids),
        (kept.file_handles(state), numbered, false),
    )
}

/// The path indexes a plan starts from and, for a release planned again, the ones it recorded:
/// [`PlanInput::path_indexes`] and [`PlanInput::path_indexes_recorded`].
type Paths<'a> = (
    Option<&'a BTreeSet<PathIndex>>,
    Option<&'a BTreeSet<PathIndex>>,
);

/// `(target, bridges)`: [`PlanInput::target`] and [`PlanInput::bridges`]; `(paths, ids)`: [`Paths`]
/// and [`PlanInput::ids`]; `(older_files, numbered_held, keep_path_indexes)`: the fields of
/// [`PlanInput`] of those names.
fn plan_for(
    (state, kept): (&State, &Recorded),
    (target, bridges): (&[Manifest], Bridges<'_>),
    retired: &Retired,
    app_role: &AppRole,
    ((path_indexes, path_indexes_recorded), ids): (Paths<'_>, Ids),
    (older_files, numbered_held, keep_path_indexes): (bool, bool, bool),
) -> Result<Plan, InstallError> {
    let catalog = state.catalog()?;
    zn_schema::plan(&PlanInput {
        path_indexes,
        path_indexes_recorded,
        older_files,
        numbered_held,
        ids,
        keep_path_indexes,
        bridges,
        loose: match bridges {
            Bridges::Judged(_) => &kept.loose,
            Bridges::AsListed => &[],
        },
        ..PlanInput::new(&state.installed, &catalog, target, retired, app_role)
    })
    .map_err(InstallError::Plan)
}

async fn set_phase(m: &Migrator, id: i64, phase: ReleasePhase) -> Result<(), InstallError> {
    m.set_release_phase(id, phase)
        .await
        .map_err(InstallError::db("recording the release phase"))
}

/// Applies the steps of `phase` in order; returns how many ran. With `edges`, the delete jobs' edge
/// key is taken right before the first step that adds a foreign key into an installed table (after
/// the drain of any live job started since the pre-check) and released right after the last one
/// commits, or when a step fails ([`crate::cascade::EdgeHold`]).
pub(crate) async fn run(
    m: &Migrator,
    plan: &Plan,
    phase: Phase,
    gate: &Gate,
    mut edges: Option<&mut crate::cascade::EdgeHold<'_>>,
) -> Result<usize, InstallError> {
    let mut ran = 0;
    for (i, step) in plan.steps.iter().filter(|s| s.phase == phase).enumerate() {
        if let Some(e) = edges.as_deref_mut()
            && i == e.first()
        {
            e.take(m).await?;
        }
        match apply(m, step, gate).await {
            Ok(applied) => ran += usize::from(applied),
            Err(error) => {
                if let Some(e) = edges.as_deref_mut() {
                    e.release_quietly(m).await;
                }
                return Err(error);
            }
        }
        if let Some(e) = edges.as_deref_mut()
            && i == e.last()
        {
            e.release(m).await?;
        }
    }
    Ok(ran)
}

async fn apply(m: &Migrator, step: &Step, gate: &Gate) -> Result<bool, InstallError> {
    let retry = gate.retry.for_step(!step.op.in_transaction());
    let mut tried = 0;
    loop {
        match m.apply_op(&step.op).await {
            Ok(ran) => return Ok(ran),
            Err(error) if retry.again(tried, &error) => {
                let wait = retry.wait(tried);
                tracing::warn!(step = %step.note(), ?wait, %error, "tables busy or deadlocked; trying again");
                tokio::time::sleep(wait).await;
                tried += 1;
            }
            Err(error) => {
                if let Some(index) =
                    numbered_index(&step.op).filter(|_| error.sqlstate() == Some(UNIQUE_VIOLATION))
                {
                    return Err(numbers_repeat(m, step, index, gate.statement).await);
                }
                return Err(InstallError::Db {
                    step: step.note(),
                    error,
                });
            }
        }
    }
}

/// The plan from the installed state to `target`; for a release resumed without its steps
/// ([`resumed_plan`]) as it was planned: one that recorded no path indexes without them, any other
/// with only the ones it recorded, so its hash matches; the next run adds the rest
/// (docs/decisions.md section 5 "Indexes for declared paths"). The same for one recorded before the installed numbered fields' indexes were
/// planned (7.17 part 4, #573), and for one recorded before ids were generated always ([`older_ids`]).
/// `keep_path_indexes` ([`PlanInput::keep_path_indexes`]) is for a new plan on a newer database, never
/// for a release planned again.
fn plan_toward(
    r: &Releases,
    target: &[Manifest],
    retired: &Retired,
    app_role: &AppRole,
    keep_path_indexes: bool,
) -> Result<Plan, InstallError> {
    let resumed = r.expanding.as_ref().map(|e| &e.state);
    let older = resumed.is_some_and(|recorded| recorded.path_indexes.is_none());
    let older_numbered = r.expanding.is_some() && !r.numbered.expanding;
    // Built when the settled release says they are not, unless an older framework's release resumes.
    let numbered = r.numbered.settled || older_numbered;
    // A release a framework from before file references recorded resumes as it was planned.
    let older_files = r
        .expanding
        .as_ref()
        .is_some_and(|e| e.kept.file_handles(&e.state));
    let ids = if older_ids(r) {
        Ids::Older
    } else {
        settled_ids(r.ids.settled)
    };
    let held = r.state.held_path_indexes()?;
    let recorded = resumed.map(State::held_path_indexes).transpose()?;
    let bridges = match &r.expanding {
        Some(e) => r.kept.as_planned(&e.kept),
        None => r.kept.judged(),
    };
    plan_for(
        (&r.state, &r.kept),
        (target, bridges),
        retired,
        app_role,
        (((!older).then_some(&held), recorded.as_ref()), ids),
        (older_files, numbered, keep_path_indexes),
    )
}

// ── the relaxed columns (docs/decisions.md section 3 "A field made optional during a rolling
// deploy") ──

/// The newest release a run starts from, whatever its phase; 0 on a fresh database.
fn newest(r: &Releases) -> i64 {
    r.expanding
        .as_ref()
        .map(|e| e.id)
        .or_else(|| r.settled.as_ref().map(|s| s.id))
        .unwrap_or(0)
}

/// The columns `plan` makes nullable, sorted and without repeats: every `DROP NOT NULL`, whatever
/// the field's kind (a step names a column, never a kind), so a column no page sorts on is waited
/// for too, which costs time, never rows.
pub(crate) fn relaxed(plan: &Plan) -> Vec<RelaxedColumn> {
    let set: BTreeSet<RelaxedColumn> = plan
        .steps
        .iter()
        .filter_map(|s| match &s.op {
            DdlOp::DropNotNull { table, column } => Some(RelaxedColumn {
                table: table.as_str().to_owned(),
                column: column.as_str().to_owned(),
            }),
            _ => None,
        })
        .collect();
    set.into_iter().collect()
}

/// `ZN-M162` when `plan` makes a column nullable while the newest release (`newest`, `unfinished`
/// when it is an expand that stopped part way) is not the one the last run of a framework with the
/// view marked, or while a server of a framework without the view is connected; never under
/// [`Gate::contract`], when no older release serves.
async fn refuse_relax_before_view(
    m: &Migrator,
    plan: &Plan,
    (newest, unfinished): (i64, bool),
    view: &View,
    gate: &Gate,
) -> Result<(), InstallError> {
    let columns = relaxed(plan);
    if columns.is_empty() || gate.contract {
        return Ok(());
    }
    if view.mark.map(|k| k.release) != Some(newest) {
        return Err(InstallError::RelaxBeforeView {
            release: newest,
            columns: named(&columns),
            cause: RelaxCause::Unmarked { unfinished },
        });
    }
    let seen = m
        .older_servers_seen()
        .await
        .map_err(InstallError::db("counting the older servers"))?;
    refuse_seen(seen, newest, &columns)
}

/// The most times a run reads the database's clock again while the relax wait has not passed on it
/// (each sleeps what is left): past it, `ZN-M163`.
const CLOCK_ROUNDS: u32 = 8;

/// Records the columns `plan` makes nullable as release `id`'s, then waits the relax wait
/// ([`View::wait`]) from the record's acknowledged commit, on the database's clock, so every server
/// reads them before any `NOT NULL` goes; nothing for a plan that relaxes nothing, and no wait under
/// [`Gate::contract`]. A resumed run records and waits again: the steps already in place are
/// skipped, the rest wait as the first did. Three statements: the record, the clock after it and
/// one look at the clock after the sleep (more only when the database's clock lags this one),
/// which also counts the older servers and checks the session ([`refuse_seen`]).
async fn relax(
    m: &Migrator,
    plan: &Plan,
    id: i64,
    view: &View,
    gate: &Gate,
) -> Result<(), InstallError> {
    let columns = relaxed(plan);
    if columns.is_empty() {
        return Ok(());
    }
    m.record_relaxed(id, &columns)
        .await
        .map_err(InstallError::db("recording the relaxed columns"))?;
    if gate.contract {
        return Ok(());
    }
    let wait = view.wait();
    let from = m
        .database_clock()
        .await
        .map_err(InstallError::db("reading the database clock"))?;
    tracing::info!(
        columns = columns.len(),
        wait_ms = view.wait_ms(),
        "columns made nullable recorded; waiting for every server to read them"
    );
    let (from, wait_ms, relaxing) = (from.as_str(), view.wait_ms(), &columns[..]);
    // Each look at the clock counts the older servers again, so one that connected during the wait
    // is refused (`ZN-M162`) before `NOT NULL` goes; the record stays, and a run again waits again.
    #[cfg(feature = "test-clock")]
    let sleep = |d| gate.relax_sleep.sleep(d);
    #[cfg(not(feature = "test-clock"))]
    let sleep = tokio::time::sleep;
    wait_on_clock(wait, wait_ms, sleep, move || async move {
        let (left, seen) = m
            .relax_wait_left(from, wait_ms)
            .await
            .map_err(InstallError::db("reading the database clock"))?;
        refuse_seen(seen, id, relaxing)?;
        Ok(left)
    })
    .await
}

/// Forgets the relaxed columns of release `id` and older, once its contract ran: no server of the
/// release before it serves any more. The ones of `loose`, its loose columns, stay listed: records
/// may hold no value in them for as long as they have no `NOT NULL`.
async fn forget_relaxed(m: &Migrator, id: i64, loose: &[Loose]) -> Result<(), InstallError> {
    m.prune_relaxed(id, &bridges::columns(loose))
        .await
        .map_err(InstallError::db("forgetting the relaxed columns"))
}

/// `out` once the newest release (`newest`) is marked with this run's G as seen by a framework with
/// the view: the only write of a run that changes no release, and none when the mark already says
/// so.
async fn marked(
    m: &Migrator,
    out: Schema,
    newest: i64,
    view: &View,
) -> Result<Schema, InstallError> {
    if view.marks(newest) {
        return Ok(out);
    }
    m.set_relaxed_mark(newest, view.own_ms)
        .await
        .map_err(InstallError::db("marking the relaxed view"))?;
    Ok(out)
}

/// `out` for a target that serves as it is. On a newer `zn`'s database nothing is written: the list
/// of loose columns and the mark are the newer one's too.
async fn served(
    m: &Migrator,
    out: Schema,
    (newest, r, view): (i64, &Releases, &View),
    gate: &Gate,
) -> Result<Schema, InstallError> {
    if !gate.newer.is_empty() {
        return Ok(out);
    }
    list_loose(m, newest, &r.kept.loose).await?;
    marked(m, out, newest, view).await
}

/// The run's finish: release `id` moved to `phase`, and the newest release (`newest`) marked with
/// this run's G as seen by a framework with the view, in one statement, so a run that stops before
/// it leaves neither.
async fn finish(
    m: &Migrator,
    id: i64,
    phase: ReleasePhase,
    newest: i64,
    view: &View,
) -> Result<(), InstallError> {
    m.set_release_phase_marked(id, phase, newest, view.own_ms)
        .await
        .map_err(InstallError::db("recording the release phase"))
}

/// The releases ([`releases`]) and the relaxed mark, in one statement.
async fn releases_marked(m: &Migrator) -> Result<(Releases, Option<Mark>), InstallError> {
    let (latest, mark) = m
        .latest_releases_marked(3)
        .await
        .map_err(InstallError::db("reading the schema release"))?;
    Ok((from_rows(latest)?, mark))
}

/// The run's G and the mark it started from.
#[derive(Debug, Clone, Copy)]
pub(crate) struct View {
    /// This run's G (`ZN_RELAX_WAIT_MS`), in ms: what the mark stores after it.
    own_ms: i64,
    mark: Option<Mark>,
}

impl View {
    pub(crate) fn new(gate: &Gate, mark: Option<Mark>) -> Self {
        Self {
            own_ms: i64::try_from(gate.relax_wait.as_millis()).unwrap_or(i64::MAX),
            mark,
        }
    }

    /// What a relax waits (ms): this run's G or the mark's floor, whichever is longer, since a
    /// server trusts at most the stored G and a lowered one keeps the one before for its length.
    fn wait_ms(&self) -> i64 {
        self.mark
            .map_or(self.own_ms, |k| k.floor_ms.max(self.own_ms))
    }

    fn wait(&self) -> Duration {
        Duration::from_millis(u64::try_from(self.wait_ms()).unwrap_or(0))
    }

    /// Whether the mark already names `newest` with this run's G.
    fn marks(&self, newest: i64) -> bool {
        self.mark
            .is_some_and(|k| k.release == newest && k.wait_ms == self.own_ms)
    }
}

// ── the relax wait on the database's clock ──

/// Sleeps `wait`, then what `remaining` says is left of it (ms, each sleep at most `wait`), until it
/// says nothing is: at most [`CLOCK_ROUNDS`] reads, past them `ZN-M163` naming `wait_ms`. `sleep` is
/// `tokio::time::sleep` outside tests and `remaining` reads the database's clock ([`relax`]).
async fn wait_on_clock<S, SF, R, RF>(
    wait: Duration,
    wait_ms: i64,
    mut sleep: S,
    mut remaining: R,
) -> Result<(), InstallError>
where
    S: FnMut(Duration) -> SF,
    SF: Future<Output = ()>,
    R: FnMut() -> RF,
    RF: Future<Output = Result<i64, InstallError>>,
{
    let mut next = wait;
    for _ in 0..CLOCK_ROUNDS {
        sleep(next).await;
        let left = remaining().await?;
        if left <= 0 {
            return Ok(());
        }
        next = Duration::from_millis(left.unsigned_abs()).min(wait);
    }
    Err(InstallError::RelaxClock {
        wait_ms,
        rounds: CLOCK_ROUNDS,
    })
}

/// Whether `plan` adds a `file` field's reference column ([`zn_engine::physical::FILE_SUFFIX`]): a
/// new `file` field, or the empty handle of one an older framework planned, moved.
fn moves_file_handles(plan: &Plan) -> bool {
    plan.catalog.iter().any(|c| {
        matches!(c, CatalogChange::AddColumn { column, .. }
            if zn_engine::physical::is_file_reference(column))
    })
}

// ── the servers a relax sees ──

/// `columns` as `table.column`, for a refusal.
fn named(columns: &[RelaxedColumn]) -> Vec<String> {
    columns
        .iter()
        .map(|c| format!("{}.{}", c.table, c.column))
        .collect()
}

/// `ZN-M166` when `seen` came from a backend that does not hold the run's lock (the tripwire of
/// [`held_releases`]), `ZN-M162` while servers of a framework without the view are connected, as
/// release `release` makes `columns` nullable.
fn refuse_seen(seen: Seen, release: i64, columns: &[RelaxedColumn]) -> Result<(), InstallError> {
    if !seen.own_session {
        return Err(InstallError::LockNotHeld);
    }
    if seen.older > 0 {
        return Err(InstallError::RelaxBeforeView {
            release,
            columns: named(columns),
            cause: RelaxCause::OlderServers {
                connections: seen.older,
            },
        });
    }
    Ok(())
}

// ── the run's lock ──

/// [`releases`], read right after the run takes the migration lock with the tripwire for it in
/// the same statement: `ZN-M166` when the backend that answered does not hold the lock, so a
/// statement handed to another backend (a pooler in transaction or statement mode) stops the run
/// before anything is applied. Never a proof that no pooler is there (docs/decisions.md section 3
/// "The run's own session"). The same statement says whether the run's partition step has work
/// for `due` (docs/decisions.md section 5 "Tenants already up to date"), and which framework
/// migrations of the ledger are not in `known` (none when no list is given).
pub(crate) async fn held_releases(
    m: &Migrator,
    due: &zn_sql::control::migrator::Due,
    known: Option<&[String]>,
) -> Result<(Releases, bool, Vec<String>), InstallError> {
    let start = m
        .latest_releases_held_due(3, due, known)
        .await
        .map_err(InstallError::db("reading the schema release"))?;
    refuse_unheld(start.held)?;
    Ok((from_rows(start.releases)?, start.due, start.unknown))
}

/// `ZN-M166` unless the backend that answered holds the run's lock.
fn refuse_unheld(held: bool) -> Result<(), InstallError> {
    if held {
        Ok(())
    } else {
        Err(InstallError::LockNotHeld)
    }
}

// ── the relax wait's sleep in tests ──

/// What a relax's wait sleeps on, for tests only (the feature `test-clock`, which only this crate's
/// own dev-dependency enables): the wall clock, or a gate a test opens, so a test decides what
/// happens during the wait without assuming anything about how long it takes.
#[cfg(feature = "test-clock")]
#[derive(Debug, Clone, Default)]
pub enum RelaxSleep {
    /// `tokio::time::sleep`, as every build without the feature.
    #[default]
    Wall,
    /// Each sleep tells `asleep` it started (`notify_one`: after the record committed and the
    /// clock was read), then lasts until `wake` is notified, whatever its length.
    Gated {
        asleep: std::sync::Arc<tokio::sync::Notify>,
        wake: std::sync::Arc<tokio::sync::Notify>,
    },
}

#[cfg(feature = "test-clock")]
impl RelaxSleep {
    async fn sleep(&self, wait: Duration) {
        match self {
            Self::Wall => tokio::time::sleep(wait).await,
            Self::Gated { asleep, wake } => {
                asleep.notify_one();
                wake.notified().await;
            }
        }
    }
}

/// The same switch: the wall clock, or the same gate.
#[cfg(feature = "test-clock")]
impl PartialEq for RelaxSleep {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Wall, Self::Wall) => true,
            (Self::Gated { asleep, wake }, Self::Gated { asleep: a, wake: w }) => {
                std::sync::Arc::ptr_eq(asleep, a) && std::sync::Arc::ptr_eq(wake, w)
            }
            _ => false,
        }
    }
}

#[cfg(feature = "test-clock")]
impl Eq for RelaxSleep {}

/// A plan that changes the database even with the same target: its path indexes change (a database
/// installed before them gets them on the next run; docs/decisions.md section 5 "Indexes for
/// declared paths"), its file handles move to references (7.8), it builds a numbered field's
/// unique index (7.17 part 4, #573), it makes installed ids generated always ([`flips_ids`]), or it
/// frees the required columns of a bridge that waits (a database whose releases did not know of
/// held bridges, decisions 5 "A held bridge"): with the same target nothing else drops a `NOT NULL`.
fn changes_alone(plan: &Plan) -> bool {
    changes_path_indexes(plan)
        || !relaxed(plan).is_empty()
        || builds_numbered_indexes(plan)
        || moves_file_handles(plan)
        || flips_ids(plan)
}

/// A plan that builds a numbered field's unique index: a new numbered field, or an installed one
/// whose state does not say it holds its index (docs/decisions.md 7.17 part 4, #573).
fn builds_numbered_indexes(plan: &Plan) -> bool {
    plan.steps.iter().any(|s| numbered_index(&s.op).is_some())
}

/// The numbered field's unique index `op` builds, if it builds one.
fn numbered_index(op: &DdlOp) -> Option<&PartialIndex> {
    match op {
        DdlOp::CreatePartialIndex(p) if matches!(p.filter, IndexFilter::Numbered { .. }) => Some(p),
        _ => None,
    }
}

/// `unique_violation`: a unique index build found a value twice.
const UNIQUE_VIOLATION: &str = "23505";

/// A numbered field's unique index whose build its rows refused (`23505`): the `INVALID` index
/// the build left is dropped (a failure there is logged; the next run drops it before it builds
/// again), the numbers held more than once are counted tenant by tenant (each tenant with repeats
/// logged with its count), and the answer is `ZN-H819`, which names the field and the count, never a
/// value or a tenant, and carries the tenants to hold (docs/decisions.md 7.17 part 4, #573): none
/// when the drop or the count failed, since a release finished without the index needs it gone.
async fn numbers_repeat(
    m: &Migrator,
    step: &Step,
    index: &PartialIndex,
    statement: zn_sql::partition::StatementLimit,
) -> InstallError {
    let drop = DdlOp::DropIndex {
        name: index.index.name.clone(),
    };
    let dropped = match m.apply_op(&drop).await {
        Ok(_) => true,
        Err(error) => {
            tracing::warn!(step = %step.note(), %error, "dropping the index a failed build left");
            false
        }
    };
    let (count, tenants) = match m.numbered_duplicates(index, statement).await {
        Ok(repeated) => {
            log_repeats(step, &repeated);
            let count = Some(repeated.iter().map(|(_, n)| n).sum());
            (count, if dropped { repeated } else { Vec::new() })
        }
        Err(error) => {
            tracing::warn!(step = %step.note(), %error, "counting the numbers held twice");
            (None, Vec::new())
        }
    };
    InstallError::NumberedDuplicates {
        field: step.subject.clone(),
        count,
        tenants,
    }
}

/// What [`without_numbered`] recorded: the release, the plan hash it replaced and the one it
/// recorded, and the approval carried over to the plan without the builds ([`carry`]; `None` when
/// it does not carry).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Remarked {
    pub release: i64,
    pub was: String,
    pub now: String,
    pub approved: Option<String>,
}

/// After the rows of some tenants refused a numbered field's unique index (the executor held them):
/// records the expanding release as one that does not build the installed numbered fields'
/// indexes, with the hash and the steps of its plan without them, so the next [`schema`] finishes
/// it without them and its contract runs those steps; the next run builds them again
/// (docs/decisions.md 7.17 part 4). The plan without the builds is the recorded steps less those
/// builds ([`builds_installed_number`]); for a release without steps both plans are made again. So
/// `approved` carries over only as [`carry`] allows. Two statements: the releases read, then the
/// mark, which is idempotent ([`Migrator::mark_release_older`]).
///
/// # Errors
/// `ZN-M079` without an expanding release, or when it is not one this framework recorded with its
/// numbered indexes nor one already marked with the same hash; the plan's errors; `ZN-M080`.
pub(crate) async fn without_numbered(
    m: &Migrator,
    (target, retired, app_role): (&[Manifest], &Retired, &AppRole),
    approved: Option<&str>,
) -> Result<Remarked, InstallError> {
    let mut r = releases(m).await?;
    let Some(e) = r.expanding.clone() else {
        return Err(InstallError::Record(
            "no expanding release to finish without its numbered indexes".to_owned(),
        ));
    };
    let (id, recorded) = (e.id, e.sha);
    let (full, reduced) = if let Ok(steps) = steps::read(&recorded, e.steps.as_ref()) {
        let full = recorded_plan(steps, zn_schema::dev_builds(target));
        let mut reduced = full.clone();
        reduced
            .steps
            .retain(|s| !builds_installed_number(&s.op, &r.state));
        (full, reduced)
    } else {
        let full = plan_toward(&r, target, retired, app_role, false)?;
        r.numbered.expanding = false;
        (full, plan_toward(&r, target, retired, app_role, false)?)
    };
    let now = plan_sha256(&reduced);
    let marked = m
        .mark_release_older(id, &now, steps::to_json(&reduced, &now)?)
        .await
        .map_err(InstallError::db(
            "recording the release without its numbered indexes",
        ))?;
    if !marked {
        return Err(InstallError::Record(format!(
            "release {id} is not the expanding release that recorded the numbered fields' indexes, \
             nor one recorded without them with the same plan; nothing was marked"
        )));
    }
    let approved = carry(approved, &full, &reduced).filter(|_| plan_sha256(&full) == recorded);
    Ok(Remarked {
        release: id,
        was: recorded,
        now,
        approved,
    })
}

// ── while repeated numbers last | docs/decisions.md 7.17 part 4 ──

/// The approval of `full` carried over to `reduced`, the same plan without the numbered fields'
/// unique index builds: the hash of `reduced` when `approved` is the hash of `full` and `full`
/// without those builds is `reduced` step for step, in order. `None` otherwise, so a plan that
/// differs in any other way is refused as unapproved (`ZN-M071`) like any other.
pub(crate) fn carry(approved: Option<&str>, full: &Plan, reduced: &Plan) -> Option<String> {
    if approved? != plan_sha256(full) {
        return None;
    }
    let kept = full
        .steps
        .iter()
        .filter(|s| numbered_index(&s.op).is_none());
    kept.eq(reduced.steps.iter()).then(|| plan_sha256(reduced))
}

/// The plan without the numbered fields' unique index builds, and the repeats that keep them
/// waiting, when the target is the installed one, no release is resumed and those builds are the
/// plan's only change, while tenants are held for repeated numbers ([`Gate::numbers_held`]) or held
/// for another reason (`held`, those known when the run starts: every one while the builds are
/// unbuilt, [`crate::hold::ContractHolds::known`]) under a settled release still expanded
/// (docs/decisions.md 7.17 part 4). Each numbered index `plan`
/// builds is counted in order until one repeats; then the run plans without the builds, so it
/// records no release and tries no build its rows refuse, and the repeats name the tenants to hold.
/// With a tenant held for another reason the run plans without the builds whatever the count says,
/// so the hold never refuses the run (`ZN-M091`) and the walk moves that tenant first; the next run
/// builds (a warning names how many and the first of them). Once nothing repeats any more, a tenant
/// behind the settled release is the schema half's to see ([`behind_first`]). Otherwise the plan
/// runs as it is when nothing repeats any more or a count failed
/// (logged; the build then finds out). A new target is never held back here: it records its
/// release and tries the build once, as any run. The count is [`Migrator::numbered_duplicates`]:
/// two round trips per page of 500 tenants and one to restore the session, per index counted.
async fn while_repeating(
    m: &Migrator,
    r: &Releases,
    (target, retired, app_role): (&[Manifest], &Retired, &AppRole),
    (gate, held): (&Gate, &[i64]),
    plan: Plan,
) -> Result<(Plan, Option<Repeats>), InstallError> {
    // Only a settled release still expanded makes a hold refuse the run (`ZN-M091`, its contract
    // runs first); once it is contracted a new release's contract waits for the held tenant anyway.
    let holding = held;
    let held = !held.is_empty()
        && r.settled
            .as_ref()
            .is_some_and(|s| s.phase == ReleasePhase::Expanded);
    let waits = (held || !gate.numbers_held.is_empty())
        && r.expanding.is_none()
        && r.settled.is_some()
        && r.state.target == target
        && builds_numbered_indexes(&plan);
    if !waits {
        return Ok((plan, None));
    }
    let ids = settled_ids(r.ids.settled);
    let from = (&r.state, &r.kept);
    let reduced = plan_next(from, target, retired, app_role, (false, true, false, ids))?;
    if changes_alone(&reduced) {
        return Ok((plan, None));
    }
    for step in &plan.steps {
        let Some(index) = numbered_index(&step.op) else {
            continue;
        };
        match m.numbered_duplicates(index, gate.statement).await {
            Ok(tenants) if tenants.is_empty() => {}
            Ok(tenants) => {
                log_repeats(step, &tenants);
                tracing::warn!(
                    step = %step.note(),
                    tenants = tenants.len(),
                    "numbers still repeat; the numbered fields' unique indexes wait, and no release is recorded"
                );
                let field = step.subject.clone();
                return Ok((reduced, Some(Repeats { field, tenants })));
            }
            Err(error) => {
                tracing::warn!(step = %step.note(), %error, "counting the numbers held twice before the build");
                break;
            }
        }
    }
    // Held tenants never wait on a build that is the only change: the walk moves them first.
    if held {
        tracing::warn!(
            tenants = holding.len(),
            first = ?first_ids(holding),
            "tenants under a hold: the numbered fields' unique indexes wait, and no release is recorded"
        );
        return Ok((reduced, None));
    }
    Ok((plan, None))
}

/// The plan of the run and its hash: the one a release still expanding is finished with
/// ([`resumed_plan`]), else the one from the installed state toward `target` ([`plan_toward`]),
/// without the numbered fields' unique index builds while their repeats last
/// ([`while_repeating`]).
///
/// # Errors
/// `ZN-M086` when it would resume a release recorded with another plan, `ZN-M079` one planned for
/// another role; the plan's errors.
async fn planned(
    m: &Migrator,
    r: &Releases,
    (target, retired, app_role): (&[Manifest], &Retired, &AppRole),
    gate: &Gate,
    held: &[i64],
) -> Result<(Plan, String, Option<Repeats>), InstallError> {
    if let Some(e) = &r.expanding {
        let plan = resumed_plan(r, e, (target, retired, app_role))?;
        return Ok((plan, e.sha.clone(), None));
    }
    let plan = plan_toward(r, target, retired, app_role, !gate.newer.is_empty())?;
    let (plan, repeats) =
        while_repeating(m, r, (target, retired, app_role), (gate, held), plan).await?;
    let sha = plan_sha256(&plan);
    Ok((plan, sha, repeats))
}

/// The operator's list of tenants to fix: one warning each, a tenant id and a count, never a value.
fn log_repeats(step: &Step, repeated: &[(i64, u64)]) {
    for (tenant, count) in repeated {
        tracing::warn!(
            tenant,
            count,
            field = %step.subject,
            "a tenant's records hold numbers more than once; the field's unique index cannot be built"
        );
    }
}

// ── the install waits for delete jobs (docs/decisions.md 5 "The install waits for delete jobs") ──

/// The hold of a plan whose expand steps add a foreign key into an installed table, after its
/// pre-check (the listing, and the breaker and the drain when it finds live jobs); `None` without
/// such a step, at no statement more. A refused pre-check adds what its waits cost to `cascade`
/// and reports the run's waits so far (#793); else the hold keeps them for [`expand`].
async fn prechecked<'d>(
    m: &Migrator,
    plan: &Plan,
    (installed, waiting): (&State, &[&Held]),
    db: &'d zn_sql::Db,
    gate: &Gate,
    cascade: &mut crate::cascade::CascadeWaits,
) -> Result<Option<crate::cascade::EdgeHold<'d>>, InstallError> {
    let Some(steps) = crate::cascade::edge_steps(m, plan, installed, waiting).await? else {
        return Ok(None);
    };
    let mut hold = crate::cascade::EdgeHold::new(db, steps, gate.cascade_wait);
    if let Err(e) = hold.precheck(m).await {
        *cascade = cascade.and(hold.waits());
        return Err(e.with_waits(*cascade));
    }
    Ok(Some(hold))
}

/// Release `id`'s relaxes ([`relax`]), then its expand steps ([`run`]) under `edges`, with what
/// the waits cost added to `cascade` whether the steps succeed or not; a refusal reports the run's
/// waits so far (#793).
pub(crate) async fn expand(
    m: &Migrator,
    plan: &Plan,
    (id, view): (i64, &View),
    gate: &Gate,
    mut edges: Option<crate::cascade::EdgeHold<'_>>,
    cascade: &mut crate::cascade::CascadeWaits,
) -> Result<usize, InstallError> {
    relax(m, plan, id, view, gate).await?;
    let expanded = run(m, plan, Phase::Expand, gate, edges.as_mut()).await;
    if let Some(e) = &edges {
        // Added: the pending release's contract lock may have waited before in the same run.
        *cascade = cascade.and(e.waits());
    }
    expanded.map_err(|e| e.with_waits(*cascade))
}

// ── every contract runs under the contract lock | review of #768 ──

/// What a contract checks under the contract lock: the run's tenants
/// ([`crate::hold::ContractHolds::run`]) over the tables of `state` and, for the run's own release,
/// of `next`; `new_target` for the pending release's contract a new target runs first.
fn contract_check<'a>(
    holds: &crate::hold::ContractHolds<'a>,
    state: &State,
    next: Option<&State>,
    gate: &Gate,
    new_target: bool,
) -> crate::cascade::ContractCheck<'a> {
    let tables: BTreeSet<String> = state
        .tables
        .iter()
        .chain(next.map_or(&[][..], |n| n.tables.as_slice()))
        .map(|t| t.table.clone())
        .collect();
    crate::cascade::ContractCheck {
        db: holds.db(),
        tables: tables.into_iter().collect(),
        run: holds.run(),
        wait: gate.cascade_wait,
        new_target,
        asked: gate.contract,
    }
}

/// The contract steps of `plan` (release `release`'s), under the contract lock (`check`;
/// [`crate::cascade::lock_contract`]), which is released after them on every path.
///
/// # Errors
/// `ZN-M091` from the lock; a step's error; `ZN-M079`, `ZN-M080` from the release.
pub(crate) async fn locked(
    m: &Migrator,
    check: &crate::cascade::ContractCheck<'_>,
    release: i64,
    plan: &Plan,
    gate: &Gate,
    waits: &mut crate::cascade::CascadeWaits,
) -> Result<usize, InstallError> {
    crate::cascade::lock_contract(m, check, release, waits).await?;
    match run(m, plan, Phase::Contract, gate, None).await {
        Ok(ran) => crate::cascade::unlock_contract(m).await.map(|()| ran),
        Err(e) => {
            crate::cascade::unlock_contract_quietly(m).await;
            Err(e)
        }
    }
}

/// The run's own release `id` after its expand steps: contracted under the contract lock when
/// asked for (`check`), else left `Expanded`. A refusal of the lock (`ZN-M091`) leaves it
/// `Expanded` too, as a contract not asked for, so the next run serves it and contracts it later.
///
/// # Errors
/// `ZN-M091`; a step's error; `ZN-M079`, `ZN-M080`.
async fn close_own(
    m: &Migrator,
    (id, view): (i64, &View),
    (plan, loose): (&Plan, &[Loose]),
    gate: &Gate,
    check: Option<&crate::cascade::ContractCheck<'_>>,
    out: &mut Schema,
) -> Result<(), InstallError> {
    let Some(check) = check else {
        return finish(m, id, ReleasePhase::Expanded, id, view).await;
    };
    if let Err(e) = crate::cascade::lock_contract(m, check, id, &mut out.cascade).await {
        finish(m, id, ReleasePhase::Expanded, id, view).await?;
        return Err(e);
    }
    let closed = async {
        set_phase(m, id, ReleasePhase::Expanded).await?;
        let ran = run(m, plan, Phase::Contract, gate, None).await?;
        forget_relaxed(m, id, loose).await?;
        finish(m, id, ReleasePhase::Contracted, id, view).await?;
        Ok::<_, InstallError>(ran)
    }
    .await;
    match closed {
        Ok(ran) => {
            crate::cascade::unlock_contract(m).await?;
            out.ran += ran;
            out.contracted = Some(id);
            Ok(())
        }
        Err(e) => {
            crate::cascade::unlock_contract_quietly(m).await;
            Err(e)
        }
    }
}

// ── a contract waits for every tenant of its release | #849 ──

/// Refuses the contract of the pending `release` (asked for, or run first by a new target,
/// `new_target`) while any tenant of the database has not finished its data steps: its finished
/// target recorded before the release for another target, or none (`ZN-M091`; docs/decisions.md 5
/// "A contract waits for every tenant of its release"), as [`behind`] lists them, or `listed`
/// when the schema half listed them already ([`behind_first`]). A contract changes the shared
/// tables for every tenant, so a run for some tenants (`zn tenant create`, `zn migrate` for a few)
/// sees the others too. On this path no tenant is under an unreleased hold of a code other than
/// repeated numbers (`ContractHeld` refused before), so one refusal names one rule's set: the
/// holds' first, then, once they are released or moved, the tenants behind. Before the contract
/// lock, so nothing changed.
///
/// # Errors
/// `ZN-M091`; `ZN-M080`, `ZN-M079`.
async fn refuse_behind(
    holds: &crate::hold::ContractHolds<'_>,
    release: i64,
    new_target: bool,
    listed: Option<Vec<zn_sql::query::TenantId>>,
) -> Result<(), InstallError> {
    let behind = match listed {
        Some(listed) => listed,
        None => behind(holds.db(), release).await?,
    };
    if behind.is_empty() {
        return Ok(());
    }
    Err(InstallError::ContractBehind {
        release,
        tenants: behind.iter().map(|t| t.0).collect(),
        new_target,
    })
}

/// Records the release of `plan` (its SHA-256 `sha`) as expanding, before its steps, so a run that
/// stops part way can only be resumed toward this target: the state `next` it goes to, the bridges
/// that wait in it (`held`), the loose columns, and the key of the run's target
/// ([`Gate::sync_key`]: a tenant whose finished target holds it is not behind this release). Marked
/// with this run's G in the same statement, so a run that stops right after resumes it as this
/// framework's own release. Its id.
///
/// # Errors
/// `ZN-M080`.
async fn record(
    m: &Migrator,
    (plan, sha): (&Plan, &str),
    (next, held): (&State, &[Held]),
    gate: &Gate,
    view: &View,
) -> Result<i64, InstallError> {
    let new = NewRelease {
        state: next.to_json()?,
        steps: steps::to_json(plan, sha)?,
        held: bridges::document(held)?,
        loose: bridges::document(&plan.loose)?,
    };
    let key = (ReleasePhase::Expanding, sha, gate.sync_key.as_str());
    m.insert_release_marked(key, new, view.own_ms)
        .await
        .map_err(InstallError::db("recording the schema release"))
}

/// The tenants of the database that have not finished the data steps of `release`, by id
/// (docs/decisions.md 5 "A contract waits for every tenant of its release"): the reviewed
/// cross-tenant listing `zn_behind_tenants` (tenant ids only; decisions 7.1 "Tenants behind a
/// release listed across tenants", one statement per 10,000 tenants of the database), less the
/// tenants under a hold an operator released whose code is not repeated numbers: "only the new
/// release fixes its data", so the hold no longer holds back the contract (decisions 5 "Releasing
/// a hold"), and the tenant moves with the new target. Their holds are read only for the tenants
/// behind ([`crate::hold::holds_among`]): nothing without one; else the held tenants' listing up
/// to the highest of them and one statement per tenant both held and behind, so the cost follows
/// the held tenants behind, never the tenants.
///
/// # Errors
/// `ZN-M080` for a database error, `ZN-M079` for a hold row this crate did not write.
async fn behind(
    db: &zn_sql::Db,
    release: i64,
) -> Result<Vec<zn_sql::query::TenantId>, InstallError> {
    let mut listed = db
        .behind_pages(release, zn_sql::across::MAX_BEHIND_LIMIT)
        .await
        .map_err(InstallError::db(
            "listing the tenants behind the pending release (zn_behind_tenants, from \
             sql-0020-behind-tenants: run zn migrate)",
        ))?;
    let released: std::collections::HashSet<zn_sql::query::TenantId> =
        crate::hold::holds_among(db, &listed)
            .await?
            .into_iter()
            .filter(|(h, released)| *released && h.code != crate::hold::NUMBERS)
            .map(|(h, _)| h.tenant)
            .collect();
    listed.retain(|t| !released.contains(t));
    Ok(listed)
}

/// Before a run of the installed target whose only change is its own work (path indexes, file
/// handles, a held bridge's required columns, the numbered fields' index builds: [`changes_alone`]), not asked to contract, with no
/// release expanding and the settled one `pending` expanded: the tenants behind that release
/// ([`behind`]). Such a run would contract the pending release first, and the contract refuses
/// while a tenant is behind (`ZN-M091`) before any walk could move it, on every run: so while one
/// is, the run plans nothing (the empty plan and its hash replace `plan` and `sha`; nothing
/// recorded, no contract, a warning with how many and the first ids) and its walk moves the run's
/// tenants; the next run contracts and records. The listing is `None` when the run is not such a
/// run (nothing read); otherwise it is handed to [`refuse_behind`], so it is read once
/// (docs/decisions.md 5 "A contract waits for every tenant of its release", "No deadlock").
///
/// # Errors
/// As [`behind`].
async fn behind_first(
    db: &zn_sql::Db,
    (r, target, gate): (&Releases, &[Manifest], &Gate),
    pending: Option<&Release>,
    (plan, sha): (Plan, String),
) -> Result<(Plan, String, Option<Vec<zn_sql::query::TenantId>>), InstallError> {
    let Some(release) = pending else {
        return Ok((plan, sha, None));
    };
    if gate.contract || r.expanding.is_some() || r.state.target != target || !changes_alone(&plan) {
        return Ok((plan, sha, None));
    }
    let listed = behind(db, release.id).await?;
    if listed.is_empty() {
        return Ok((plan, sha, Some(listed)));
    }
    let ids: Vec<i64> = listed.iter().map(|t| t.0).collect();
    tracing::warn!(
        release = release.id,
        tenants = ids.len(),
        first = ?first_ids(&ids),
        "tenants behind the pending release: the run plans nothing until a walk moves them; run zn migrate \
         for every tenant, and a held tenant moves once its data is fixed or its hold is released (zn tenant release)"
    );
    let none = empty_plan();
    let sha = plan_sha256(&none);
    Ok((none, sha, Some(listed)))
}

/// The first ten of `ids`, for a warning (its count says how many there are).
fn first_ids(ids: &[i64]) -> &[i64] {
    &ids[..ids.len().min(10)]
}

// ── ids generated always | docs/decisions.md 5 "Ids generated always" (#754) ──

/// Whether the release `r` resumes was recorded by a framework from before ids were generated
/// always ([`Release::ids_always`] false): it is finished as it was planned ([`Ids::Older`]), and
/// the next run flips the installed tables.
fn older_ids(r: &Releases) -> bool {
    r.expanding.is_some() && !r.ids.expanding
}

/// How a plan from the settled release makes ids: its tables generated always already
/// ([`Ids::Held`]) when a framework from #754 recorded it, else not yet, so the plan flips each
/// installed model table ([`Ids::Adopt`]; also on a fresh database, where there is none).
pub(crate) fn settled_ids(always: bool) -> Ids {
    if always { Ids::Held } else { Ids::Adopt }
}

/// How the settled release planned its ids from the one before it, planned again for its contract:
/// as [`settled_ids`] of the one before when a framework from #754 recorded it (`always`), else as
/// before #754 ([`Ids::Older`]), so the plan made again hashes to the one it recorded.
fn recorded_ids(always: bool, before: bool) -> Ids {
    if always {
        settled_ids(before)
    } else {
        Ids::Older
    }
}

/// A plan that makes an installed model table's id generated always ([`Ids::Adopt`]).
fn flips_ids(plan: &Plan) -> bool {
    plan.steps
        .iter()
        .any(|s| matches!(s.op, DdlOp::IdentityAlways { .. }))
}

// ── a release runs the steps it recorded | docs/decisions.md 5 "The install executor" (#985) ──

/// The recorded `steps` as the plan a run applies toward `target`, whose dev builds a run still
/// refuses (`ZN-M070`). What the plan changed in the catalog is in the state the release recorded.
fn recorded_plan(steps: Vec<Step>, disabled: Vec<String>) -> Plan {
    Plan {
        steps,
        disabled,
        ..empty_plan()
    }
}

/// The plan the pending contract of `release` (the settled one of `r`) runs: the steps it recorded,
/// or, for one without steps of its own plan, the plan made again as it was recorded
/// ([`plan_recorded`]), with why.
///
/// # Errors
/// `ZN-M079` when the plan made again hashes otherwise than the recorded one, or when the release
/// was planned for another role; the plan's errors.
fn pending_plan(
    r: &Releases,
    release: &Release,
    app_role: &AppRole,
) -> Result<(Plan, Option<NotRecorded>), InstallError> {
    let why = match steps::read(&release.plan_sha256, release.steps.as_ref()) {
        Ok(steps) => {
            steps::same_role(release.id, &steps, app_role)?;
            return Ok((recorded_plan(steps, r.state.target.dev_builds()), None));
        }
        Err(why) => why,
    };
    let numbered = (r.numbered.before, r.numbered.settled);
    let ids = recorded_ids(r.ids.settled, r.ids.before);
    let before = (&r.before, &r.kept_before);
    let plan = plan_recorded(before, (&r.state, &r.kept), (numbered, ids), app_role)?;
    if plan_sha256(&plan) != release.plan_sha256 {
        return Err(InstallError::Record(format!(
            "the contract of release {} planned again differs from the plan it recorded ({}); run \
             zn migrate --contract with the release of zn that recorded it, then this one",
            release.id, why.0
        )));
    }
    Ok((plan, Some(why)))
}

/// The plan that finishes the release `e` still expanding: the steps it recorded, or, for one
/// without steps of its own plan, the plan made again as it was recorded ([`plan_toward`]).
///
/// # Errors
/// `ZN-M086` when the lockfiles retire other ids than the release recorded, or the plan made again
/// hashes otherwise than the recorded one: resuming would bind it to objects the recorded plan
/// half-built. `ZN-M079` when it was planned for another role; the plan's errors.
fn resumed_plan(
    r: &Releases,
    e: &Expanding,
    (target, retired, app_role): (&[Manifest], &Retired, &AppRole),
) -> Result<Plan, InstallError> {
    let unfinished = InstallError::Unfinished { release: e.id };
    match steps::read(&e.sha, e.steps.as_ref()) {
        Ok(steps) => {
            if e.state.retired() != *retired {
                return Err(unfinished);
            }
            steps::same_role(e.id, &steps, app_role)?;
            Ok(recorded_plan(steps, zn_schema::dev_builds(target)))
        }
        Err(why) => {
            warn_again(e.id, &why);
            let plan = plan_toward(r, target, retired, app_role, false)?;
            if plan_sha256(&plan) != e.sha {
                return Err(unfinished);
            }
            Ok(plan)
        }
    }
}

/// The plan of `release` a run contracts ([`pending_plan`]); said in the log when it was planned
/// again, and why.
fn to_contract(r: &Releases, release: &Release, app_role: &AppRole) -> Result<Plan, InstallError> {
    let (plan, again) = pending_plan(r, release, app_role)?;
    if let Some(why) = again {
        tracing::warn!(
            release = release.id,
            cause = %why.0,
            "the release's own steps cannot be run as recorded; its plan is made again and must \
             be the one it recorded"
        );
    }
    Ok(plan)
}

/// Whether `op` builds the unique index of a numbered field `installed` holds already: the build
/// [`without_numbered`] leaves out, never a new field's.
fn builds_installed_number(op: &DdlOp, installed: &State) -> bool {
    let Some(PartialIndex {
        index,
        filter: IndexFilter::Numbered { column },
    }) = numbered_index(op)
    else {
        return false;
    };
    installed
        .tables
        .iter()
        .filter(|t| t.table == index.table.as_str())
        .any(|t| {
            installed.columns.iter().any(|c| {
                (&c.field.module, c.field.model) == (&t.model.module, t.model.model)
                    && c.column == column.as_str()
            })
        })
}

// ── the bridges that wait, and the loose columns | docs/decisions.md 5 "A held bridge" (#1083) ──

impl Releases {
    /// [`versions`] of the settled release and `target`. A bridge that waited and held nothing is no
    /// removal when it is taken off the module path.
    pub(crate) fn compared(&self, target: &[Manifest]) -> Versions {
        let mut compared = versions(&self.state.installed, target);
        compared.removed.retain(|m| !self.kept.held_nothing(m));
        compared
    }

    /// The bridges of `target` that wait, judged from what the release it serves recorded: the
    /// settled one, or the one before it (`one_behind`), whose server knows nothing of the newer
    /// one's.
    pub(crate) fn waiting(&self, target: &[Manifest], one_behind: bool) -> Vec<Held> {
        let (kept, state) = if one_behind {
            (&self.kept_before, &self.before)
        } else {
            (&self.kept, &self.state)
        };
        kept.modules(state, target).held().to_vec()
    }
}

/// Lists the loose columns of the settled release as relaxed again, under the newest release
/// (`newest`), so a server reads a page sorted by one of them safely. A framework from before #1083
/// empties the list with its contract; this one keeps them ([`forget_relaxed`]), so the write
/// matters only after a run of an older one, which nothing recorded tells. Nothing is sent without
/// a loose column. No wait: their `NOT NULL` is gone already.
async fn list_loose(m: &Migrator, newest: i64, loose: &[Loose]) -> Result<(), InstallError> {
    if loose.is_empty() {
        return Ok(());
    }
    m.record_relaxed(newest, &bridges::columns(loose))
        .await
        .map_err(InstallError::db("listing the loose columns"))
}

/// The contract a run would run first, as `zn plan` shows it
/// ([`crate::Executor::installed_numbered`]).
#[derive(Debug)]
pub struct PendingContract {
    /// The release still waiting for it.
    pub release: i64,
    /// Its contract steps, or why no run of this zn can run it (`ZN-M079`).
    pub steps: Result<Vec<Step>, InstallError>,
    /// Why its plan is made again, for a release without steps of its own plan.
    pub again: Option<String>,
}

/// The pending contract of `r`; `None` when its newest release is contracted or still expanding.
pub(crate) fn pending_contract(r: &Releases, app_role: &AppRole) -> Option<PendingContract> {
    let release = r
        .settled
        .as_ref()
        .filter(|s| s.phase == ReleasePhase::Expanded)?;
    let (steps, again) = match pending_plan(r, release, app_role) {
        Ok((plan, again)) => {
            let contract = plan.steps.into_iter();
            let contract = contract.filter(|s| s.phase == Phase::Contract).collect();
            (Ok(contract), again.map(|w| w.0))
        }
        Err(e) => (Err(e), None),
    };
    Some(PendingContract {
        release: release.id,
        steps,
        again,
    })
}

// ── a run's gate from its options (docs/decisions.md 5, #986) ──

impl Gate {
    /// The gate of a run with `options`: `sync_key` the key of its target, `numbers_held` the tenants
    /// held for repeated numbers, `newer` the ledger's framework migrations this binary does not know.
    pub(crate) fn of(
        options: &crate::Options,
        sync_key: &str,
        numbers_held: Vec<i64>,
        newer: Vec<String>,
    ) -> Self {
        Self {
            allowed: options.allowed,
            approved: options.approved.clone(),
            contract: options.contract,
            downgrade: options.downgrade,
            retry: options.retry,
            numbers_held,
            relax_wait: options.relax_wait,
            #[cfg(feature = "test-clock")]
            relax_sleep: options.relax_sleep.clone(),
            statement: options.partition_statement,
            cascade_wait: options.cascade_wait.get(),
            sync_key: sync_key.to_owned(),
            newer,
            resumes: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_back_off_up_to_a_cap() {
        let r = Retry {
            attempts: 5,
            first_delay: Duration::from_millis(100),
            max_delay: Duration::from_millis(350),
        };
        let waits: Vec<u128> = (0..4).map(|n| r.delay(n).as_millis()).collect();
        assert_eq!(waits, [100, 200, 350, 350]);
        assert_eq!(Retry::DEFAULT.delay(40), Retry::DEFAULT.max_delay);
    }

    fn failed(sqlstate: Option<&str>) -> DbError {
        DbError::Query {
            sqlstate: sqlstate.map(str::to_owned),
            constraint: None,
            message: "x".into(),
        }
    }

    #[test]
    fn waits_are_jittered_between_half_and_all_of_the_delay() {
        let r = Retry::DEFAULT;
        for n in [0, 1, 3, 40] {
            let delay = r.delay(n);
            let draws: Vec<Duration> = (0..200).map(|_| r.wait(n)).collect();
            assert!(
                draws.iter().all(|d| *d >= delay / 2 && *d <= delay),
                "{n}: {draws:?}"
            );
            assert!(
                draws.windows(2).any(|w| w[0] != w[1]),
                "{n}: spread, not constant"
            );
        }
        let none = Retry {
            first_delay: Duration::ZERO,
            ..Retry::DEFAULT
        };
        assert_eq!(none.wait(0), Duration::ZERO);
        assert_eq!(Retry::DEFAULT.attempts, 6, "the first try and five retries");
    }

    #[test]
    fn busy_locks_and_lost_deadlocks_are_tried_again_while_tries_are_left() {
        let r = Retry {
            attempts: 3,
            ..Retry::DEFAULT
        };
        for state in RETRIED {
            assert!(r.again(0, &failed(Some(state))), "{state}");
            assert!(r.again(1, &failed(Some(state))), "{state}");
            assert!(!r.again(2, &failed(Some(state))), "{state}: no tries left");
        }
        assert!(!r.again(0, &failed(Some("23505"))));
        assert!(!r.again(0, &failed(None)));
        assert!(!r.again(0, &DbError::Connect("x".into())));
        let once = Retry {
            attempts: 1,
            ..Retry::DEFAULT
        };
        assert!(!once.again(0, &failed(Some("40P01"))));
    }

    #[test]
    fn a_concurrent_step_is_tried_twice_at_most_and_any_other_as_the_policy_says() {
        let busy = failed(Some("55P03"));
        let tries = |r: Retry| {
            let mut n = 1;
            while n < 100 && r.again(n - 1, &busy) {
                n += 1;
            }
            n
        };
        assert_eq!(tries(Retry::DEFAULT.for_step(false)), 6, "every other step");
        assert_eq!(
            tries(Retry::DEFAULT.for_step(true)),
            2,
            "a concurrent step: twice the concurrent lock wait at worst"
        );
        let once = Retry {
            attempts: 1,
            ..Retry::DEFAULT
        };
        assert_eq!(tries(once.for_step(true)), 1, "never more than asked");
        assert_eq!(
            Retry::DEFAULT.for_step(true).first_delay,
            Retry::DEFAULT.first_delay
        );
    }

    #[test]
    fn a_relax_waits_the_longest_of_its_wait_and_the_mark_floor() {
        let view = |own_ms, mark| View { own_ms, mark };
        let mark = |release, wait_ms, floor_ms| {
            Some(Mark {
                release,
                wait_ms,
                floor_ms,
            })
        };
        // No mark yet: its own G.
        assert_eq!(view(30_000, None).wait_ms(), 30_000);
        assert!(!view(30_000, None).marks(1));
        // A stored G longer than its own: the stored one, which servers may still trust.
        assert_eq!(view(30_000, mark(4, 60_000, 60_000)).wait_ms(), 60_000);
        // A lowered G still young: the one before is the floor.
        assert_eq!(view(10_000, mark(4, 10_000, 30_000)).wait_ms(), 30_000);
        // A shorter stored G: its own.
        assert_eq!(
            view(30_000, mark(4, 20_000, 20_000)).wait(),
            Duration::from_secs(30)
        );
        // The mark is written again only when it names another release or another G.
        assert!(view(30_000, mark(4, 30_000, 30_000)).marks(4));
        assert!(!view(30_000, mark(4, 30_000, 30_000)).marks(5));
        assert!(!view(20_000, mark(4, 30_000, 30_000)).marks(4));
    }

    // ── the relax wait on the database's clock ──

    /// Runs [`wait_on_clock`] with a wait of 30 s over `answers` (the remaining ms each read gives;
    /// a read past them is an error), and returns its result, the sleeps and the reads made.
    async fn clock_run(answers: &[i64]) -> (Result<(), InstallError>, Vec<Duration>, usize) {
        let wait = Duration::from_secs(30);
        let sleeps = std::cell::RefCell::new(Vec::new());
        let reads = std::cell::Cell::new(0_usize);
        let out = wait_on_clock(
            wait,
            30_000,
            |d| {
                sleeps.borrow_mut().push(d);
                std::future::ready(())
            },
            || {
                let n = reads.get();
                reads.set(n + 1);
                std::future::ready(
                    answers
                        .get(n)
                        .copied()
                        .ok_or_else(|| InstallError::Record("read past the answers".into())),
                )
            },
        )
        .await;
        (out, sleeps.into_inner(), reads.get())
    }

    #[tokio::test]
    async fn the_relax_wait_ends_when_the_clock_passed_it_and_refuses_after_its_rounds() {
        let wait = Duration::from_secs(30);
        // Passed at the first read: one sleep of the whole wait.
        let (out, sleeps, reads) = clock_run(&[0]).await;
        assert!(out.is_ok(), "{out:?}");
        assert_eq!((sleeps, reads), (vec![wait], 1));
        // A lagging clock: each sleep is what is left, never more than the wait.
        let (out, sleeps, reads) = clock_run(&[1_500, 90_000, -3]).await;
        assert!(out.is_ok(), "{out:?}");
        assert_eq!(reads, 3);
        assert_eq!(sleeps, [wait, Duration::from_millis(1_500), wait]);
        // At the limit: eight reads that all say time is left are ZN-M163, and a ninth is never made.
        let (out, sleeps, reads) = clock_run(&[1; 9]).await;
        assert_eq!(reads, 8);
        assert_eq!(sleeps.len(), 8);
        assert!(sleeps.iter().all(|d| *d <= wait), "{sleeps:?}");
        match out {
            Err(InstallError::RelaxClock { wait_ms, rounds }) => {
                assert_eq!((wait_ms, rounds), (30_000, CLOCK_ROUNDS));
                assert_eq!(rounds, 8);
            }
            other => panic!("not ZN-M163: {other:?}"),
        }
        // Passed at the eighth read: no refusal.
        let mut late = [1; 8];
        late[7] = 0;
        let (out, _, reads) = clock_run(&late).await;
        assert!(out.is_ok(), "{out:?}");
        assert_eq!(reads, 8);
        // A failed read stops the wait with its error.
        let (out, _, reads) = clock_run(&[]).await;
        assert!(matches!(out, Err(InstallError::Record(_))), "{out:?}");
        assert_eq!(reads, 1);
    }

    #[test]
    fn a_plan_moves_file_handles_when_it_adds_a_file_reference() {
        let field = zn_engine::physical::FieldKey {
            model: zn_engine::physical::ModelKey {
                module: "shop".into(),
                stable_id: 1,
            },
            declared_by: "shop".into(),
            stable_id: 6,
        };
        let add = |column: &str| {
            let column = zn_sql::Ident::new(column).unwrap_or_else(|e| panic!("{e}"));
            let mut plan = empty_plan();
            plan.catalog.push(CatalogChange::AddColumn {
                field: field.clone(),
                column,
            });
            plan
        };
        assert!(moves_file_handles(&add("sheet__file")));
        assert!(!moves_file_handles(&add("sheet")));
        assert!(!moves_file_handles(&empty_plan()));
    }

    // ── the servers a relax sees ──

    #[test]
    fn a_relax_is_refused_off_its_session_first_then_beside_older_servers() {
        let columns = [RelaxedColumn {
            table: "t".into(),
            column: "c".into(),
        }];
        let seen = |older, own_session| Seen { older, own_session };
        assert!(refuse_seen(seen(0, true), 4, &columns).is_ok());
        // Off the run's session the count means nothing: ZN-M166, whatever it says.
        for older in [0, 3] {
            let e = refuse_seen(seen(older, false), 4, &columns).err();
            assert!(matches!(e, Some(InstallError::LockNotHeld)), "{e:?}");
        }
        match refuse_seen(seen(2, true), 4, &columns) {
            Err(InstallError::RelaxBeforeView {
                release,
                columns,
                cause: RelaxCause::OlderServers { connections },
            }) => assert_eq!((release, columns, connections), (4, vec!["t.c".into()], 2)),
            other => panic!("not ZN-M162: {other:?}"),
        }
    }

    // ── the run's lock ──

    #[test]
    fn a_run_goes_on_only_on_the_backend_that_holds_its_lock() {
        assert!(refuse_unheld(true).is_ok());
        let e = refuse_unheld(false).err();
        assert!(matches!(e, Some(InstallError::LockNotHeld)), "{e:?}");
    }

    // ── an approval carried over to the plan without the numbered builds ──

    fn step(op: DdlOp, subject: &str) -> Step {
        Step {
            op,
            stage: zn_schema::Stage::Index,
            phase: Phase::Expand,
            risk: Risk::R1,
            subject: subject.to_owned(),
            reason: "r".to_owned(),
        }
    }

    fn ident(s: &str) -> zn_sql::Ident {
        zn_sql::Ident::new(s).unwrap_or_else(|e| panic!("{e}"))
    }

    /// A numbered field's unique index build.
    fn build() -> Step {
        let op = DdlOp::CreatePartialIndex(PartialIndex {
            index: zn_sql::ddl::Index {
                name: ident("item__number__uq"),
                table: ident("item"),
                columns: vec![ident("tenant_id"), ident("number")],
                unique: true,
                desc_nulls_last: vec![],
            },
            filter: IndexFilter::Numbered {
                column: ident("number"),
            },
        });
        step(op, "shop:item.number")
    }

    /// Any other step.
    fn other(name: &str) -> Step {
        step(DdlOp::DropIndex { name: ident(name) }, name)
    }

    fn plan_of(steps: Vec<Step>) -> Plan {
        let mut plan = empty_plan();
        plan.steps = steps;
        plan
    }

    #[test]
    fn an_approval_carries_only_to_the_same_plan_without_its_numbered_builds() {
        let full = plan_of(vec![other("a"), build(), other("b")]);
        let approved = plan_sha256(&full);
        let reduced = plan_of(vec![other("a"), other("b")]);
        assert_eq!(
            carry(Some(&approved), &full, &reduced),
            Some(plan_sha256(&reduced))
        );
        // Any other difference does not carry, so the plan is refused as unapproved (ZN-M071).
        let differs = [
            plan_of(vec![other("a")]),
            plan_of(vec![other("a"), other("b"), other("c")]),
            plan_of(vec![other("b"), other("a")]),
            plan_of(vec![other("a"), other("x")]),
            plan_of(vec![other("a"), build(), other("b")]),
            plan_of(vec![]),
        ];
        for reduced in &differs {
            assert_eq!(carry(Some(&approved), &full, reduced), None, "{reduced:?}");
        }
        let mut riskier = plan_of(vec![other("a"), other("b")]);
        riskier.steps[1].risk = Risk::R3;
        assert_eq!(carry(Some(&approved), &full, &riskier), None);
        // Nor does an approval of another plan, or none.
        let reduced = plan_of(vec![other("a"), other("b")]);
        assert_eq!(carry(Some(&plan_sha256(&reduced)), &full, &reduced), None);
        assert_eq!(carry(None, &full, &reduced), None);
    }

    // ── ids generated always (#754) ──

    #[test]
    fn a_plan_that_flips_ids_changes_alone_and_an_older_expanding_release_plans_as_it_was() {
        let flip = step(
            DdlOp::IdentityAlways {
                table: ident("item"),
                column: ident("id"),
            },
            "shop:item",
        );
        assert!(flips_ids(&plan_of(vec![other("a"), flip])));
        assert!(changes_alone(&plan_of(vec![step(
            DdlOp::IdentityAlways {
                table: ident("item"),
                column: ident("id"),
            },
            "shop:item",
        )])));
        assert!(!flips_ids(&plan_of(vec![other("a")])));
        assert!(!changes_alone(&plan_of(vec![other("a")])));
        let releases = |expanding: Option<State>, ours: bool| Releases {
            settled: None,
            state: State::default(),
            before: State::default(),
            kept: Recorded::default(),
            kept_before: Recorded::default(),
            has_before: false,
            expanding: expanding.map(|state| Expanding {
                id: 2,
                sha: String::new(),
                state,
                steps: None,
                kept: Recorded::default(),
            }),
            numbered: RecordedBy::default(),
            ids: RecordedBy {
                expanding: ours,
                ..RecordedBy::default()
            },
        };
        assert!(!older_ids(&releases(None, false)), "nothing resumed");
        assert!(
            older_ids(&releases(Some(State::default()), false)),
            "recorded before #754"
        );
        assert!(
            !older_ids(&releases(Some(State::default()), true)),
            "recorded by this framework"
        );
        // A plan from the settled release flips its tables until a framework from #754 recorded it.
        assert_eq!(settled_ids(false), Ids::Adopt);
        assert_eq!(settled_ids(true), Ids::Held);
        // Its contract plans again as it was recorded: from the one before when it is ours, else
        // as before #754.
        assert_eq!(recorded_ids(true, false), Ids::Adopt);
        assert_eq!(recorded_ids(true, true), Ids::Held);
        assert_eq!(recorded_ids(false, true), Ids::Older);
        assert_eq!(recorded_ids(false, false), Ids::Older);
    }
}
