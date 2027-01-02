//! Typed errors of the install executor, each with a stable `ZN-M07x`-`ZN-M09x`, `ZN-M102`,
//! `ZN-M110`, `ZN-M112`, `ZN-M114`, `ZN-M130`-`ZN-M134`, `ZN-M145`, `ZN-M160`, `ZN-M162`, `ZN-M163`, `ZN-M166` or
//! `ZN-H819` code (`docs/error-codes.md`).

use std::fmt;

use zn_engine::check::Finding;
use zn_runtime::LogicError;
use zn_schema::{PlanError, Risk};
use zn_sql::DbError;

/// The tenant ids a `ZN-M096` names before it counts the others.
const DELETE_JOBS_NAMED: usize = 10;

/// Why an install or upgrade did not happen, or stopped. Every variant names what to fix; an upgrade
/// that stopped part way is resumed by running it again.
#[derive(Debug, Clone, PartialEq)]
pub enum InstallError {
    /// `ZN-M070`: the target holds a dev build (files switched off in `module.ts`) and the database is
    /// not marked as a dev database.
    DevBuild { modules: Vec<String> },
    /// `ZN-M071`: the plan's risk is above the level applied without approval, and the approval given
    /// (if any) is not for this plan.
    Risk {
        risk: Risk,
        allowed: Risk,
        plan_sha256: String,
    },
    /// `ZN-M072`: a module's logic bundle is missing or unreadable.
    BundleMissing { module: String, message: String },
    /// `ZN-M073`: the bundle's SHA-256 differs from the manifest's `logic.sha256`.
    BundleHash {
        module: String,
        expected: String,
        found: String,
    },
    /// `ZN-M074`: the bundle does not compile or load in the runtime.
    BundleLoad { module: String, error: LogicError },
    /// `ZN-M075`: the loaded bundle does not export a function the manifest lists.
    BundleExports {
        module: String,
        missing: Vec<String>,
    },
    /// `ZN-M076`: a module folder on the module path cannot be read, holds an invalid manifest, or a
    /// module name appears twice.
    Source { path: String, message: String },
    /// `ZN-M077`: the target manifests do not load (`zn check` errors).
    Manifests(Vec<Finding>),
    /// `ZN-M078`: the schema planner refused the plan.
    Plan(PlanError),
    /// `ZN-M079`: the installed record in the database cannot be read back.
    Record(String),
    /// `ZN-M080`: a database step failed; `step` says which.
    Db { step: String, error: DbError },
    /// `ZN-M081`: a stored compute failed while recomputing.
    Logic {
        module: String,
        function: String,
        error: LogicError,
    },
    /// `ZN-M082`: a module's `schema.lock.json` cannot be read.
    Lockfile { module: String, message: String },
    /// `ZN-M083`: a recomputed value does not fit its field.
    Value {
        model: String,
        field: String,
        message: String,
    },
    /// `ZN-M084`: the target drops installed modules.
    Removed { modules: Vec<String> },
    /// `ZN-M085`: the target lowers the version of installed modules while raising others.
    Downgrade { modules: Vec<String> },
    /// `ZN-M086`: a run toward another target stopped part way (release `release` is `expanding`).
    Unfinished { release: i64 },
    /// `ZN-M087`: the data connection is not filtered by row-level security (a superuser, a
    /// `BYPASSRLS` role, or a login that switched roles).
    DataRole(String),
    /// `ZN-M088`: shipped data files (`data/`, `demo/`) do not pass their checks; one line per finding.
    Data(Vec<String>),
    /// `ZN-M089`: shipped records break logic constraints of their model once loaded, or a call on
    /// them reads a batch over the logic input limit or its answer memory (`ZN-L612`).
    DataBroken { module: String, broken: Vec<String> },
    /// `ZN-M090`: the database refuses shipped records of `model` (a unique value the tenant already
    /// holds, a reference, a required or check constraint).
    DataRefused {
        model: String,
        keys: Vec<String>,
        error: DbError,
    },
    /// `ZN-M091`: a new target would first run the contract of `release` while `tenants` are held.
    ContractHeld { release: i64, tenants: Vec<i64> },
    /// `ZN-M110`: the rows per recompute page (`ZN_INSTALL_PAGE_ROWS`, `zn migrate --page-rows`)
    /// are not a whole number from [`crate::PageRows::MIN`] to [`crate::PageRows::MAX`]; `given` is
    /// the value as written.
    PageRows { given: String },
    /// `ZN-M112`: a recompute page's lock wait (`ZN_INSTALL_PAGE_LOCK_MS`) is not a whole number of
    /// milliseconds from [`crate::PageLock::MIN_MS`] to [`crate::PageLock::MAX_MS`]; `given` is the
    /// value as written.
    PageLock { given: String },
    /// `ZN-M130`: a recompute page's compute call ran past the engine's deadline (`ZN-L601`) or
    /// out of its memory limit (`ZN-L602`). Above one row the executor halves the page and tries
    /// again; at one row the tenant is held ([`crate::hold`]) and the run carries on. Boxed: the
    /// page's names would make every install error larger.
    PageLimit(Box<PastLimit>),
    /// `ZN-M131`: a recompute page's compute deadline (`ZN_INSTALL_COMPUTE_MS`, `zn migrate
    /// --compute-ms`) is not a whole number of milliseconds from [`crate::ComputeDeadline::MIN_MS`]
    /// to [`crate::ComputeDeadline::MAX_MS`]; `given` is the value as written.
    ComputeMs { given: String },
    /// `ZN-M132`: `zn tenant release` was given a tenant that is not held, or whose hold an
    /// operator already released (`released`: by whom and when), which the next install run moves.
    NotHeld {
        tenant: i64,
        released: Option<(String, String)>,
    },
    /// `ZN-M133`: the reason or the operator of a hold release is empty or longer than
    /// [`crate::hold::RELEASE_TEXT_MAX`] characters (`what` says which).
    ReleaseText { what: &'static str, chars: usize },
    /// `ZN-M134`: a hold cannot be released now: an install run (a server's start or `zn
    /// migrate`) holds the migration lock, or the framework migration that adds the release is not
    /// applied yet (`why` says which).
    ReleaseNotNow { tenant: i64, why: NotNow },
    /// `ZN-M145`: a recompute page's time budget (`ZN_INSTALL_PAGE_BUDGET_MS`, `zn migrate
    /// --page-budget-ms`) is not a whole number of milliseconds from [`crate::PageBudget::MIN_MS`]
    /// to [`crate::PageBudget::MAX_MS`]; `given` is the value as written.
    PageBudget { given: String },
    /// `ZN-M160`: the database refuses values computed for `model` (an integrity error, class
    /// `23`: a unique, reference, required or check constraint the tenant's own data now breaks),
    /// in the data step's compute cascade or in a recompute page (`rows`: its first and last id).
    /// A retry never gets past it, so the tenant is held ([`crate::hold`]) and the run carries on
    /// (SDK-12). Also a new total whose rows are in two currencies, which the logic refuses
    /// (`ZN-H871`, [`RefusedBy::Mixed`]), naming its one record. Boxed like `PageLimit`, so every
    /// install error stays small.
    ComputeRefused(Box<Refused>),
    /// `ZN-M150`-`ZN-M155`: the run's partition step failed or was refused (docs/decisions.md 7.7);
    /// the code is the partition error's. Boxed like `PageLimit`.
    Partitions(Box<zn_sql::partition::PartitionError>),
    /// `ZN-M162`: the plan makes `columns` (`table.column`) nullable while the newest release
    /// (`release`, 0 for none) was recorded by a framework without the relaxed-column view, or one
    /// ran after this one, or while servers of such a framework are connected (`cause`): they may
    /// still serve and would skip the rows a null lands in (docs/decisions.md section 3 "A field
    /// made optional during a rolling deploy"). Nothing ran.
    RelaxBeforeView {
        release: i64,
        columns: Vec<String>,
        cause: RelaxCause,
    },
    /// `ZN-M163`: after recording the columns it makes nullable, the run read the database's clock
    /// `rounds` times and it still had not passed the relax wait (`wait_ms`) from the record's
    /// commit: the database's clock lags or went back. Nothing was dropped; the record stays, and
    /// a run again waits again.
    RelaxClock { wait_ms: i64, rounds: u32 },
    /// `ZN-M166`: a statement of the run landed on a database backend that does not hold its
    /// migration lock, so the lock may not keep a second run out (a pooler in transaction or
    /// statement mode hands statements to other backends). A tripwire for the lock, checked right
    /// after it is taken and at each look at the older servers and the clock of a relax; never a
    /// proof that no pooler is there (docs/decisions.md section 3 "The run's own session").
    /// The run stops there and drops nothing; a recorded column stays recorded.
    LockNotHeld,
    /// `ZN-A561`-`ZN-A565`: the audit record of an operator action (a hold release) was refused or
    /// could not be written, so the action rolled back with it (docs/decisions.md 7.7 "No action
    /// without its record"); the code is the audit error's.
    Audit(zn_sql::audit::AuditError),
    /// `ZN-H819`: the unique index of the numbered field `field` (`model.field`) cannot be built:
    /// its rows hold `count` numbers more than once (`None` when counting them failed too), which
    /// a field installed numbered before the planner built that index can (docs/decisions.md 7.17
    /// part 4, #573). The run dropped the index the failed build left; `tenants` are the tenants
    /// whose rows repeat with their counts, by id (empty when counting failed), which the executor
    /// holds ([`InstallError::NumbersHeld`]) before it finishes the release without the index, and
    /// stops with this error only when it knows none. Never a value, nor a tenant, in the text.
    NumberedDuplicates {
        field: String,
        count: Option<u64>,
        tenants: Vec<(i64, u64)>,
    },
    /// `ZN-H819`, a tenant's hold: its rows hold `count` numbers of the numbered field `field` more
    /// than once, so the field's unique index cannot be built; the tenant stays held until its
    /// numbers are its own and a run builds the index (docs/decisions.md 7.17 part 4). Never a value
    /// in the text.
    NumbersHeld { field: String, count: u64 },
    /// `ZN-M096`: delete jobs too big for one request still run past `ZN_INSTALL_CASCADE_WAIT_MS`
    /// (docs/decisions.md 5 "The install waits for delete jobs"), or cannot end at all: `tenants`
    /// are the tenants with such a job, by id; `stuck`, those of them held with a job past its
    /// point of no return (`deleting` or `blocked`), which cannot move until the tenant does.
    /// `steps` are the foreign keys the schema half would add (constraint names; empty: the data
    /// half, before a tenant's data step), `in_part` whether the phase ran in part. Tenant ids and
    /// constraint names only, never a value. `waited_ms`: how long the run waited for delete jobs
    /// before it ([`InstallError::with_waits`], #793).
    DeleteJobs {
        tenants: Vec<i64>,
        stuck: Vec<i64>,
        steps: Vec<String>,
        in_part: bool,
        waited_ms: u64,
    },
    /// `ZN-M102`: the install's wait for delete jobs (`ZN_INSTALL_CASCADE_WAIT_MS`, `zn migrate
    /// --cascade-wait-ms`) is not a whole number of milliseconds from [`crate::CascadeWait::MIN_MS`]
    /// to [`crate::CascadeWait::MAX_MS`]; `given` is the value as written.
    CascadeWaitMs { given: String },
    /// `ZN-M091`: a run asked to contract (`zn migrate --contract`) while `tenants` of the run, by
    /// id, have a live delete job (any state: one checking or deleting relies on their data, and in
    /// any state its records may meet a reference their logic sets): the walk may pass them over,
    /// so they would not finish the data steps of the release the contract closes
    /// (docs/decisions.md 5 "The install waits for delete jobs"). Without `--contract`, a new
    /// target's run of the pending release's contract looks for jobs checking, deleting or blocked. `release: None`: refused before the schema half, nothing
    /// changed. `Some`: refused right before that release's contract, under the contract lock (the
    /// tenants with such a job read again), or past `ZN_INSTALL_CASCADE_WAIT_MS` while a job's move
    /// into `checking` holds the lock (no tenant named); its contract steps did not run.
    /// `new_target`: the contract was the pending release's, which a new target runs first, with
    /// or without `--contract`; the new release's expand needs it, so the whole run is refused,
    /// nothing changed, and the pending release stays expanded and serves; it refuses only once
    /// the run waited `ZN_INSTALL_CASCADE_WAIT_MS` for those tenants (#793). `waited_ms`: how long
    /// the run waited for delete jobs before it ([`InstallError::with_waits`]).
    ContractJobs {
        release: Option<i64>,
        tenants: Vec<i64>,
        new_target: bool,
        waited_ms: u64,
    },
    /// `ZN-M096`, never the run's own answer: a tenant's data step would point a reference of
    /// `model` its logic sets (a recompute's write, a shipped record's function default or stored
    /// compute) at a record of `target` a delete job is deleting (docs/decisions.md 2.2 "Deletes too
    /// big for one request"). The page or the module's load is rolled back and the walk passes the
    /// tenant over, trying it again in the run's one wait once none of the `checked` targets is
    /// being deleted any more (one probe per poll until then); a tenant still waiting at its end is
    /// named by [`InstallError::DeleteJobs`]. `target` is the first checked reference column's (in
    /// column order) of the write that met it: a write cannot tell which check left a row out.
    /// Model ids in the text, never a value; the ids of `checked` are never shown.
    Frozen {
        model: String,
        target: String,
        checked: Vec<zn_logic::effects::Checked>,
    },
    /// `ZN-M091`: the contract of the pending `release` (asked for with `zn migrate --contract`, or
    /// run first by a new target, `new_target`) while `tenants` of the database, by id, in the run
    /// or not, held or not (but for the holds that refuse with [`InstallError::ContractHeld`]),
    /// have not finished its data steps: their last finished target was recorded before the
    /// release for another target, or never (a run left them unmoved, `ZN-M096`, stopped part way
    /// or never reached them). Refused before
    /// the contract lock, nothing changed; the release stays expanded and serves
    /// (docs/decisions.md 5 "A contract waits for every tenant of its release").
    ContractBehind {
        release: i64,
        tenants: Vec<i64>,
        new_target: bool,
    },
    /// `ZN-M085`: the target only lowers versions (`modules`), but it is not the release directly
    /// before the installed one, or that one ran its contract, or a later release is expanding: the
    /// schema may no longer hold what it needs (docs/decisions.md 5 "The release before serves until
    /// the contract", #265).
    TooOld { modules: Vec<String> },
    /// `ZN-M114`: a newer zn migrated the database, and this one plans nothing there it was not told
    /// to (docs/decisions.md 5 "An older binary on a newer database", #986). Nothing was changed.
    NewerFramework(crate::newer::Newer),
}

/// Why a relax was refused (`ZN-M162`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelaxCause {
    /// The mark does not name the newest release; `unfinished` when that release is an expand
    /// that stopped part way, which only its own target resumes.
    Unmarked { unfinished: bool },
    /// Servers of a framework without the view are connected.
    OlderServers { connections: i64 },
}

/// Why a hold cannot be released now (`ZN-M134`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotNow {
    /// An install run holds the migration lock.
    RunUnderWay,
    /// The ledger lacks [`crate::schema::HOLD_RELEASE_MIGRATION`].
    NotMigrated,
}

/// The page of a `ZN-M130`: `rows` rows of `model`, ids `first` to `last`, whose call of `module`'s
/// `function` ran past the deadline (`error.code` is `Timeout`) or out of its memory limit
/// (`Memory`) with `error`.
#[derive(Debug, Clone, PartialEq)]
pub struct PastLimit {
    pub model: String,
    pub module: String,
    pub function: String,
    pub rows: u32,
    pub first: i64,
    pub last: i64,
    pub error: LogicError,
}

/// What a `ZN-M160` refused: values computed for `model`, in a recompute page of the rows `rows`
/// (first and last id) or, with `None`, in the data step's compute cascade.
#[derive(Debug, Clone, PartialEq)]
pub struct Refused {
    pub model: String,
    pub rows: Option<(i64, i64)>,
    pub error: RefusedBy,
}

/// Who refused the values of a [`Refused`].
#[derive(Debug, Clone, PartialEq)]
pub enum RefusedBy {
    /// The database, writing them.
    Db(DbError),
    /// The formula itself: its sum mixes currencies (`ZN-H871`, docs/decisions.md 7.20 part 5).
    Mixed(LogicError),
}

impl InstallError {
    /// The stable code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::DevBuild { .. } => "ZN-M070",
            Self::Risk { .. } => "ZN-M071",
            Self::BundleMissing { .. } => "ZN-M072",
            Self::BundleHash { .. } => "ZN-M073",
            Self::BundleLoad { .. } => "ZN-M074",
            Self::BundleExports { .. } => "ZN-M075",
            Self::Source { .. } => "ZN-M076",
            Self::Manifests(_) => "ZN-M077",
            Self::Plan(_) => "ZN-M078",
            Self::Record(_) => "ZN-M079",
            Self::Db { .. } => "ZN-M080",
            Self::Logic { .. } => "ZN-M081",
            Self::Lockfile { .. } => "ZN-M082",
            Self::Value { .. } => "ZN-M083",
            Self::Removed { .. } => "ZN-M084",
            Self::Downgrade { .. } | Self::TooOld { .. } => "ZN-M085",
            Self::Unfinished { .. } => "ZN-M086",
            Self::DataRole(_) => "ZN-M087",
            Self::Data(_) => "ZN-M088",
            Self::DataBroken { .. } => "ZN-M089",
            Self::DataRefused { .. } => "ZN-M090",
            Self::ContractHeld { .. } | Self::ContractJobs { .. } | Self::ContractBehind { .. } => {
                "ZN-M091"
            }
            Self::PageRows { .. } => "ZN-M110",
            Self::PageLock { .. } => "ZN-M112",
            Self::PageLimit(_) => "ZN-M130",
            Self::ComputeMs { .. } => "ZN-M131",
            Self::NotHeld { .. } => "ZN-M132",
            Self::ReleaseText { .. } => "ZN-M133",
            Self::ReleaseNotNow { .. } => "ZN-M134",
            Self::PageBudget { .. } => "ZN-M145",
            Self::ComputeRefused(_) => "ZN-M160",
            Self::Partitions(e) => e.code(),
            Self::RelaxBeforeView { .. } => "ZN-M162",
            Self::RelaxClock { .. } => "ZN-M163",
            Self::LockNotHeld => "ZN-M166",
            Self::Audit(e) => e.code(),
            Self::NumberedDuplicates { .. } | Self::NumbersHeld { .. } => "ZN-H819",
            Self::DeleteJobs { .. } | Self::Frozen { .. } => "ZN-M096",
            Self::CascadeWaitMs { .. } => "ZN-M102",
            Self::NewerFramework(_) => "ZN-M114",
        }
    }

    pub(crate) fn db(step: impl Into<String>) -> impl FnOnce(DbError) -> Self {
        let step = step.into();
        move |error| Self::Db { step, error }
    }
}

impl From<zn_logic::LogicFault> for InstallError {
    fn from(e: zn_logic::LogicFault) -> Self {
        match e {
            zn_logic::LogicFault::Db { step, error } => Self::Db { step, error },
            zn_logic::LogicFault::Value {
                model,
                field,
                message,
            } => Self::Value {
                model,
                field,
                message,
            },
            zn_logic::LogicFault::Logic {
                module,
                function,
                error,
            } => Self::Logic {
                module,
                function,
                error,
            },
            // Outside a recompute page (which names its function) and the shipped data (which
            // holds the tenant): the model whose records the call read.
            zn_logic::LogicFault::Budget { model, limit, read } => Self::Logic {
                module: model,
                function: "reading its records".to_owned(),
                error: zn_logic::error::over_input(limit, read),
            },
            // A shipped load of a tenant not held asks for the check (`Effects::frozen_refs`): the
            // walk passes the tenant over.
            zn_logic::LogicFault::Deleting {
                model,
                target,
                checked,
            } => Self::Frozen {
                model,
                target,
                checked,
            },
            // Computed money that does not fit its currency (docs/decisions.md 7.20 part 4).
            // A retry never gets past it, so the tenant is held like any refused compute.
            zn_logic::LogicFault::Money { model, error, .. } => {
                Self::ComputeRefused(Box::new(Refused {
                    model,
                    rows: None,
                    error: RefusedBy::Db(error),
                }))
            }
            // Never on the install, which does not meet delete jobs (`Effects::meets_jobs`, #833):
            // a framework bug if it ever comes, named as such.
            zn_logic::LogicFault::Relied { model, .. } => Self::Value {
                model,
                field: String::new(),
                message: "a delete job's reliance refused an install write, which never meets \
                          delete jobs (a framework bug)"
                    .to_owned(),
            },
            // Never on the install, which settles whole tenants, never a part of a write set.
            zn_logic::LogicFault::Marked => Self::Value {
                model: String::new(),
                field: String::new(),
                message: "a settle inside a mark refused an install write, which never settles \
                          in parts (a framework bug)"
                    .to_owned(),
            },
            // Never on the install, which hands no delete rows to keep (`zn_logic::Kept`).
            zn_logic::LogicFault::Kept { model } => Self::Value {
                model,
                field: String::new(),
                message: "a record a delete must leave alone refused an install write, which \
                          never asks for one (a framework bug)"
                    .to_owned(),
            },
        }
    }
}

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.code())?;
        match self {
            Self::DevBuild { modules } => write!(
                f,
                "{} is a dev build (files switched off in module.ts) and this database is not a \
                 dev database; re-enable the files, or mark a development database as dev",
                modules.join(", ")
            ),
            Self::Risk {
                risk,
                allowed,
                plan_sha256,
            } => write!(
                f,
                "the plan is {risk:?}, above {allowed:?}; approve plan {plan_sha256} to apply it"
            ),
            Self::BundleMissing { module, message } => {
                write!(f, "the logic bundle of {module} cannot be read: {message}")
            }
            Self::BundleHash {
                module,
                expected,
                found,
            } => write!(
                f,
                "the logic bundle of {module} has SHA-256 {found}, the manifest says {expected}; \
                 rebuild the module"
            ),
            Self::BundleLoad { module, error } => {
                write!(f, "the logic bundle of {module} does not load: {error}")
            }
            Self::BundleExports { module, missing } => write!(
                f,
                "the logic bundle of {module} does not export {}",
                missing.join(", ")
            ),
            Self::Source { path, message } => write!(f, "{path}: {message}"),
            Self::Manifests(findings) => {
                let errors: Vec<&Finding> = findings.iter().filter(|x| x.is_error()).collect();
                write!(f, "the modules do not load: {} error(s)", errors.len())?;
                for e in errors {
                    write!(f, "\n{} {}{}: {}", e.code, e.module, e.pointer, e.message)?;
                }
                Ok(())
            }
            Self::Plan(e) => e.fmt(f),
            Self::Record(m) => write!(f, "the installed record cannot be read: {m}"),
            Self::Db { step, error } => write!(f, "{step}: {error}"),
            Self::Logic {
                module,
                function,
                error,
            } => write!(f, "recomputing {module} {function}: {error}"),
            Self::Lockfile { module, message } => {
                write!(f, "schema.lock.json of {module}: {message}")
            }
            Self::Value {
                model,
                field,
                message,
            } => write!(f, "recomputed {model}.{field}: {message}"),
            Self::Removed { .. }
            | Self::Downgrade { .. }
            | Self::Unfinished { .. }
            | Self::TooOld { .. }
            | Self::NewerFramework(_) => self.fmt_target(f),
            Self::DataRole(m) => write!(
                f,
                "the data steps must run as a role row-level security filters: {m}"
            ),
            Self::Partitions(_) | Self::Audit(_) => self.fmt_coded(f),
            Self::NumberedDuplicates { .. } | Self::NumbersHeld { .. } => self.fmt_numbered(f),
            Self::RelaxBeforeView { .. } | Self::RelaxClock { .. } | Self::LockNotHeld => {
                self.fmt_relax(f)
            }
            Self::Data(_)
            | Self::DataBroken { .. }
            | Self::DataRefused { .. }
            | Self::ComputeRefused(_) => self.fmt_data(f),
            Self::PageRows { .. }
            | Self::PageLock { .. }
            | Self::ComputeMs { .. }
            | Self::CascadeWaitMs { .. }
            | Self::PageBudget { .. } => self.fmt_setting(f),
            Self::PageLimit(page) => page.fmt(f),
            Self::ContractHeld { .. }
            | Self::NotHeld { .. }
            | Self::ReleaseText { .. }
            | Self::ReleaseNotNow { .. } => self.fmt_hold(f),
            Self::DeleteJobs { .. } => self.fmt_delete_jobs(f),
            Self::Frozen { model, target, .. } => Self::fmt_frozen(f, model, target),
            Self::ContractJobs { .. } | Self::ContractBehind { .. } => self.fmt_contract(f),
        }?;
        self.fmt_waited(f)
    }
}

impl InstallError {
    /// The text of the data errors (`ZN-M088`-`ZN-M090`, `ZN-M160`).
    fn fmt_data(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Data(findings) => {
                write!(
                    f,
                    "the shipped data does not load: {} finding(s)",
                    findings.len()
                )?;
                for line in findings {
                    write!(f, "\n{line}")?;
                }
                Ok(())
            }
            Self::DataBroken { module, broken } => {
                write!(
                    f,
                    "the shipped records of {module} break logic constraints or read over the \
                     logic input limit"
                )?;
                for line in broken {
                    write!(f, "\n{line}")?;
                }
                Ok(())
            }
            Self::DataRefused { model, keys, error } => write!(
                f,
                "the database refuses the shipped {model} record(s) {}: {error}; a tenant record \
                 may already hold a unique value: change or delete it, then run again",
                keys.join(", ")
            ),
            Self::ComputeRefused(refused) => {
                let Refused { model, rows, error } = &**refused;
                f.write_str(match error {
                    RefusedBy::Db(_) => "the database refuses the values computed for ",
                    RefusedBy::Mixed(_) => "a total adds money in two currencies, computed for ",
                })?;
                f.write_str(model)?;
                match rows {
                    Some((first, last)) if first == last => write!(f, " row {first}")?,
                    Some((first, last)) => write!(f, " rows {first} to {last}")?,
                    None => {}
                }
                match error {
                    RefusedBy::Db(error) => write!(
                        f,
                        ": {error}; the tenant's own records break the constraint: change them, \
                         then run again"
                    ),
                    RefusedBy::Mixed(error) => write!(
                        f,
                        ": {error}; give the rows of each total one currency, then run again"
                    ),
                }
            }
            _ => Ok(()),
        }
    }

    /// The text of a refused setting (`ZN-M110`, `ZN-M112`, `ZN-M131`, `ZN-M145`).
    fn fmt_setting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PageRows { given } => write!(
                f,
                "{given:?} rows per recompute page: give a whole number from {} to {} \
                 (ZN_INSTALL_PAGE_ROWS, zn migrate --page-rows)",
                crate::PageRows::MIN,
                crate::PageRows::MAX
            ),
            Self::PageLock { given } => write!(
                f,
                "{given:?} ms for a recompute page's lock wait: give a whole number from {} to {} \
                 ({})",
                crate::PageLock::MIN_MS,
                crate::PageLock::MAX_MS,
                crate::PageLock::VAR
            ),
            Self::ComputeMs { given } => write!(
                f,
                "{given:?} ms for a recompute page's compute call: give a whole number from {} to \
                 {} ({}, zn migrate --compute-ms)",
                crate::ComputeDeadline::MIN_MS,
                crate::ComputeDeadline::MAX_MS,
                crate::ComputeDeadline::VAR
            ),
            Self::CascadeWaitMs { given } => write!(
                f,
                "{given:?} ms for the install's wait for delete jobs: give a whole number from {} \
                 to {} ({}, zn migrate --cascade-wait-ms)",
                crate::CascadeWait::MIN_MS,
                crate::CascadeWait::MAX_MS,
                crate::CascadeWait::VAR
            ),
            Self::PageBudget { given } => write!(
                f,
                "{given:?} ms for a recompute page's time budget: give a whole number from {} to \
                 {} ({}, zn migrate --page-budget-ms)",
                crate::PageBudget::MIN_MS,
                crate::PageBudget::MAX_MS,
                crate::PageBudget::VAR
            ),
            _ => Ok(()),
        }
    }

    /// The text of a contract a hold holds back (`ZN-M091`) and of a refused hold release
    /// (`ZN-M132`-`ZN-M134`).
    fn fmt_hold(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ContractHeld { release, tenants } => write!(
                f,
                "release {release} cannot be contracted while tenant(s) {} are held; fix their \
                 data and run the installed release again, then deploy the new one; when only \
                 the new one fixes them, release each hold first (zn tenant release <host> \
                 --reason <text>)",
                tenants
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::NotHeld {
                tenant,
                released: None,
            } => write!(
                f,
                "tenant {tenant} is not held: there is no hold to release"
            ),
            Self::NotHeld {
                tenant,
                released: Some((by, at)),
            } => write!(
                f,
                "the hold of tenant {tenant} was already released by {by} at {at}; the next \
                 install run moves it (zn migrate, or the server's start)"
            ),
            Self::ReleaseText { what, chars } => write!(
                f,
                "the {what} of a hold release has {chars} characters: give 1 to {}",
                crate::hold::RELEASE_TEXT_MAX
            ),
            Self::ReleaseNotNow {
                tenant,
                why: NotNow::RunUnderWay,
            } => write!(
                f,
                "an install run (zn migrate, or a server's start) is under way, so the hold of \
                 tenant {tenant} cannot be released now; release it once the run has ended"
            ),
            Self::ReleaseNotNow {
                tenant,
                why: NotNow::NotMigrated,
            } => write!(
                f,
                "the hold of tenant {tenant} cannot be released yet: this database lacks the \
                 framework migration {} that records releases; run zn migrate first",
                crate::schema::HOLD_RELEASE_MIGRATION
            ),
            _ => Ok(()),
        }
    }

    /// The text of a relax refused before the view (`ZN-M162`), past the clock (`ZN-M163`), or of a
    /// statement on a backend without the run's lock (`ZN-M166`).
    fn fmt_relax(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if matches!(self, Self::LockNotHeld) {
            return f.write_str(
                "the database backend that answered does not hold this run's migration lock, so \
                 the lock may not keep a second run out (a connection pooler in transaction or \
                 statement mode hands statements to other backends); the run stopped there and \
                 dropped nothing. \
                 Connect zn migrate to the database directly or through a pooler in session mode",
            );
        }
        if let Self::RelaxClock { wait_ms, rounds } = self {
            return write!(
                f,
                "the database clock did not pass the relax wait of {wait_ms} ms after the record \
                 of the columns made nullable, read {rounds} times; nothing was dropped, check the \
                 database host's clock and run again"
            );
        }
        let Self::RelaxBeforeView {
            release,
            columns,
            cause,
        } = self
        else {
            return Ok(());
        };
        let columns = columns.join(", ");
        match cause {
            RelaxCause::Unmarked { unfinished: false } => write!(
                f,
                "this release makes {columns} nullable, but the newest release ({release}) was \
                 not recorded by a framework that keeps the relaxed-column view, so a server still \
                 serving it may skip the rows a null lands in; deploy the framework alone first \
                 (zn migrate with the modules installed now, then every server on it), then run \
                 this release"
            ),
            RelaxCause::Unmarked { unfinished: true } => write!(
                f,
                "this release makes {columns} nullable, but the newest release ({release}) is an \
                 expand a framework without the relaxed-column view stopped part way, and only the \
                 same target may resume it; finish it with that framework, or, once no older \
                 release serves, run this one with --contract"
            ),
            RelaxCause::OlderServers { connections } => write!(
                f,
                "this release makes {columns} nullable, but {connections} connection(s) of servers \
                 without the relaxed-column view are open (named znova-server), and they may skip \
                 the rows a null lands in; roll every server onto this framework, then run this \
                 release"
            ),
        }
    }

    /// The text of delete jobs the install waits for (`ZN-M096`): at most the first ten tenant ids
    /// and the number of the others, the held ones whose job cannot move, the foreign keys of the
    /// schema half and whether its phase ran in part, and the remedy.
    fn fmt_delete_jobs(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self::DeleteJobs {
            tenants,
            stuck,
            steps,
            in_part,
            ..
        } = self
        else {
            return Ok(());
        };
        let first = |ids: &[i64]| {
            let named = ids
                .iter()
                .take(DELETE_JOBS_NAMED)
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            match ids.len().checked_sub(DELETE_JOBS_NAMED) {
                Some(more) if more > 0 => format!("{named} and {more} more"),
                _ => named,
            }
        };
        if steps.is_empty() {
            write!(
                f,
                "tenant(s) {} wait for delete jobs: a job checks or deletes their records, or a \
                 reference their logic sets would point at a record a job is deleting, so their \
                 data step cannot finish now; nothing of theirs was changed but the steps \
                 committed before (the other tenants moved)",
                first(tenants)
            )?;
        } else {
            write!(
                f,
                "tenant(s) {} have live delete jobs on tables the foreign key(s) {} point at",
                first(tenants),
                steps.join(", ")
            )?;
            f.write_str(if *in_part {
                "; the schema phase ran in part, and the next run resumes it"
            } else {
                "; nothing of the release was applied"
            })?;
        }
        if !stuck.is_empty() {
            write!(
                f,
                "; held tenant(s) {} have a job past its point of no return, which cannot move \
                 while they are held",
                first(stuck)
            )?;
        }
        f.write_str(
            ". Run zn migrate again once their delete jobs end (GET /api/v1/jobs/{id}); a job \
             blocked (ZN-J732) needs its referrer removed, and a held tenant's job past its point \
             of no return needs a release without this change that moves the tenant first",
        )
    }

    /// The text of a contract refused for delete jobs (`ZN-M091`): the first tenants by id, then
    /// how many more; for the pending release's contract a new target runs first (`new_target`),
    /// what the new target waits for.
    fn fmt_contract_jobs(
        f: &mut fmt::Formatter<'_>,
        release: Option<i64>,
        tenants: &[i64],
        new_target: bool,
    ) -> fmt::Result {
        let named = tenants
            .iter()
            .take(DELETE_JOBS_NAMED)
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let more = tenants.len().saturating_sub(DELETE_JOBS_NAMED);
        let more = if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        };
        match release {
            Some(release) if new_target => {
                let jobs = if tenants.is_empty() {
                    "a delete job moves into its checking phase (the contract lock stayed held \
                     past ZN_INSTALL_CASCADE_WAIT_MS)"
                        .to_owned()
                } else {
                    format!(
                        "tenant(s) {named}{more} have delete jobs on their records (their data \
                         steps of that release would be passed over)"
                    )
                };
                return write!(
                    f,
                    "a new target first runs the contract of release {release}, which cannot run \
                     while {jobs}; nothing was changed and release {release} stays expanded and \
                     serves. Run zn migrate again once their delete jobs end (GET \
                     /api/v1/jobs/{{id}})"
                );
            }
            None => write!(
                f,
                "the contract cannot run while tenant(s) {named}{more} have live delete jobs on \
                 their records (their data steps could be passed over); nothing was changed"
            )?,
            Some(release) if tenants.is_empty() => write!(
                f,
                "the contract of release {release} cannot run while a delete job moves into its \
                 checking phase (the contract lock stayed held past \
                 ZN_INSTALL_CASCADE_WAIT_MS); its contract steps did not run"
            )?,
            Some(release) => write!(
                f,
                "the contract of release {release} cannot run while tenant(s) {named}{more} have \
                 delete jobs on their records (their data steps could be passed over); its \
                 contract steps did not run"
            )?,
        }
        f.write_str(
            ". Run zn migrate --contract again once their delete jobs end (GET \
             /api/v1/jobs/{id}), or run without --contract: the tenants then move once their \
             jobs end and the contract runs on a later run",
        )
    }
}

impl std::error::Error for InstallError {}

impl fmt::Display for PastLimit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            model,
            module,
            function,
            rows,
            first,
            last,
            error,
        } = self;
        let (runs, ran) = match error.code {
            zn_runtime::LogicCode::Memory => (
                "runs out of the logic memory limit",
                "ran out of the logic memory limit",
            ),
            zn_runtime::LogicCode::InputBudget => (
                "reads a batch over the logic input limit or its answer memory",
                "read a batch over the logic input limit or its answer memory",
            ),
            _ => (
                "runs past the logic deadline",
                "ran past the logic deadline",
            ),
        };
        let fix = if error.code == zn_runtime::LogicCode::InputBudget {
            "read less through its depends"
        } else {
            "make the compute lighter"
        };
        if *rows <= 1 {
            write!(
                f,
                "recomputing {module} {function} on {model} row {first}: the call {runs} even on \
                 a page of one row ({error}); {fix}, then run the install again"
            )
        } else {
            write!(
                f,
                "recomputing {module} {function} on {model} ids {first} to {last}: the call {ran} \
                 on a page of {rows} rows ({error})"
            )
        }
    }
}

/// A partition error's text without its code, which [`InstallError`]'s display writes first.
impl InstallError {
    /// The text of an error that carries another crate's coded error (`ZN-M150`-`ZN-M155` of the
    /// partition step, `ZN-A561`-`ZN-A565` of an audit record): its text without its code, which
    /// [`InstallError::code`] already wrote.
    fn fmt_coded(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Partitions(e) => partition_text(e, f),
            Self::Audit(e) => {
                let text = e.to_string();
                let code = format!("{}: ", e.code());
                f.write_str(text.strip_prefix(&code).unwrap_or(&text))
            }
            _ => Ok(()),
        }
    }
}

fn partition_text(
    e: &zn_sql::partition::PartitionError,
    f: &mut fmt::Formatter<'_>,
) -> fmt::Result {
    let text = e.to_string();
    let code = format!("{}: ", e.code());
    f.write_str(text.strip_prefix(&code).unwrap_or(&text))
}

// ── a numbered field's unique index | docs/decisions.md 7.17 part 4, #573 ──

impl InstallError {
    /// The text of a target the installed release refuses (`ZN-M084`-`ZN-M086`, `ZN-M114`); moved out of
    /// `fmt` to keep it within the line limit when `ZN-H819` joined it.
    fn fmt_target(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Removed { modules } => write!(
                f,
                "the target no longer holds the installed module(s) {}; put them back on the \
                 module path, or remove them explicitly (zn migrate --downgrade)",
                modules.join(", ")
            ),
            Self::Downgrade { modules } => write!(
                f,
                "the target lowers the version of {} while raising others; deploy one release, \
                 or downgrade explicitly (zn migrate --downgrade)",
                modules.join(", ")
            ),
            Self::Unfinished { release } => write!(
                f,
                "release {release} stopped part way toward other modules, or toward these with other \
                 retired ids or planned otherwise by the zn that recorded it; run the install of \
                 those modules again to finish it first, with that zn when these are its modules"
            ),
            Self::TooOld { modules } => write!(
                f,
                "the target lowers the version of {} and is not the release before the installed \
                 one, or that one has run its contract, so the schema may not hold what it needs; \
                 deploy the installed release, or downgrade explicitly (zn migrate --downgrade)",
                modules.join(", ")
            ),
            Self::NewerFramework(newer) => write!(f, "{newer}"),
            _ => Ok(()),
        }
    }

    /// The text of a numbered field whose numbers repeat (`ZN-H819`).
    fn fmt_numbered(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Self::NumbersHeld { field, count } = self {
            return write!(
                f,
                "this tenant's records hold {count} number(s) of the numbered field {field} more \
                 than once, so its unique index cannot be built; the tenant is held until they have \
                 numbers of their own and a run builds the index"
            );
        }
        let Self::NumberedDuplicates { field, count, .. } = self else {
            return Ok(());
        };
        let held = match count {
            Some(n) => format!("{n} number(s) more than once"),
            None => "a number more than once (counting them failed)".to_owned(),
        };
        write!(
            f,
            "the numbered field {field} holds {held}, so its unique index cannot be built; the \
             run dropped the index it left and stopped. Give those records numbers of their own, \
             or retire the field and number a new one, then run again"
        )
    }
}

// ── a refused run says how long it waited for delete jobs | #793 ──

impl InstallError {
    /// A refusal for delete jobs (`ZN-M091`, `ZN-M096`) with `waits` added to the time it reports:
    /// each half adds the waits it owns once, where its refusal is made with them at hand (the
    /// schema half where a function given its waits refuses: the contract lock, the pre-check and
    /// the expand; the data half in the walk, and the schema half's at the walk's caller). Any
    /// other error is unchanged.
    #[must_use]
    pub(crate) fn with_waits(mut self, waits: crate::cascade::CascadeWaits) -> Self {
        if let Self::DeleteJobs { waited_ms, .. } | Self::ContractJobs { waited_ms, .. } = &mut self
        {
            *waited_ms = waited_ms.saturating_add(waits.waited_ms);
        }
        self
    }

    /// The end of a refusal for delete jobs: how long the run waited for them, when it did.
    fn fmt_waited(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DeleteJobs { waited_ms, .. } | Self::ContractJobs { waited_ms, .. }
                if *waited_ms > 0 =>
            {
                write!(f, " (the run waited {waited_ms} ms for delete jobs)")
            }
            _ => Ok(()),
        }
    }
}

// ── a tenant passed over for a reference to a record being deleted | docs/decisions.md 2.2 ──

impl InstallError {
    fn fmt_frozen(f: &mut fmt::Formatter<'_>, model: &str, target: &str) -> fmt::Result {
        write!(
            f,
            "{model}: a reference its logic sets would point at a record of {target} that a \
             delete job is deleting; the tenant waits for the job"
        )
    }
}

// ── a contract waits for every tenant of its release | #849 ──

impl InstallError {
    /// The text of a contract refused for delete jobs or for tenants behind its release
    /// (`ZN-M091`).
    fn fmt_contract(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ContractJobs {
                release,
                tenants,
                new_target,
                ..
            } => Self::fmt_contract_jobs(f, *release, tenants, *new_target),
            Self::ContractBehind {
                release,
                tenants,
                new_target,
            } => Self::fmt_contract_behind(f, *release, tenants, *new_target),
            _ => Ok(()),
        }
    }

    /// The text of a contract refused for tenants behind its release (`ZN-M091`): the first
    /// tenants by id, then how many more, and the way out, which for a new target (`new_target`)
    /// is the installed release run again.
    fn fmt_contract_behind(
        f: &mut fmt::Formatter<'_>,
        release: i64,
        tenants: &[i64],
        new_target: bool,
    ) -> fmt::Result {
        let named = tenants
            .iter()
            .take(DELETE_JOBS_NAMED)
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let more = match tenants.len().saturating_sub(DELETE_JOBS_NAMED) {
            0 => String::new(),
            n => format!(" and {n} more"),
        };
        let behind = format!(
            "tenant(s) {named}{more} have not finished its data steps (a run left them unmoved, \
             for delete jobs, or stopped part way)"
        );
        if new_target {
            write!(
                f,
                "a new target first runs the contract of release {release}, which cannot run \
                 while {behind}; nothing was changed and release {release} stays expanded and \
                 serves. Run zn migrate with the installed release again once any delete jobs \
                 they have end (GET /api/v1/jobs/{{id}}), so those tenants move, then deploy the \
                 new one"
            )
        } else {
            write!(
                f,
                "the contract of release {release} cannot run while {behind}; nothing was \
                 changed. Run zn migrate without --contract once any delete jobs they have end \
                 (GET /api/v1/jobs/{{id}}), so those tenants move, then contract"
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zn_runtime::LogicCode;

    #[test]
    fn every_error_starts_with_its_code() {
        let logic = LogicError::new(LogicCode::Load, "x");
        let all = [
            InstallError::DevBuild {
                modules: vec!["demo".into()],
            },
            InstallError::Risk {
                risk: Risk::R1,
                allowed: Risk::R0,
                plan_sha256: "ab".into(),
            },
            InstallError::BundleMissing {
                module: "m".into(),
                message: "x".into(),
            },
            InstallError::BundleHash {
                module: "m".into(),
                expected: "a".into(),
                found: "b".into(),
            },
            InstallError::BundleLoad {
                module: "m".into(),
                error: logic.clone(),
            },
            InstallError::BundleExports {
                module: "m".into(),
                missing: vec!["f".into()],
            },
            InstallError::Source {
                path: "p".into(),
                message: "x".into(),
            },
            InstallError::Manifests(vec![]),
            InstallError::Plan(PlanError { findings: vec![] }),
            InstallError::Record("x".into()),
            InstallError::db("step")(DbError::Connect("x".into())),
            InstallError::Logic {
                module: "m".into(),
                function: "f".into(),
                error: logic,
            },
            InstallError::Lockfile {
                module: "m".into(),
                message: "x".into(),
            },
            InstallError::Value {
                model: "m".into(),
                field: "f".into(),
                message: "x".into(),
            },
            InstallError::Removed {
                modules: vec!["m".into()],
            },
            InstallError::Downgrade {
                modules: vec!["m".into()],
            },
            InstallError::Unfinished { release: 3 },
            InstallError::DataRole("x".into()),
            InstallError::Data(vec!["base/data/x.json: y".into()]),
            InstallError::DataBroken {
                module: "m".into(),
                broken: vec!["x".into()],
            },
            InstallError::DataRefused {
                model: "m:x".into(),
                keys: vec!["k".into()],
                error: DbError::Connect("x".into()),
            },
            InstallError::ContractHeld {
                release: 4,
                tenants: vec![1, 2],
            },
            InstallError::PageLimit(Box::new(PastLimit {
                model: "m:x".into(),
                module: "m".into(),
                function: "f".into(),
                rows: 1,
                first: 7,
                last: 7,
                error: LogicError::new(LogicCode::Timeout, "x"),
            })),
            InstallError::ComputeRefused(Box::new(Refused {
                model: "m".into(),
                rows: Some((1, 2)),
                error: RefusedBy::Db(zn_sql::DbError::Connect("x".into())),
            })),
        ]
        .into_iter()
        .chain(release_errors())
        .chain(relax_errors())
        .chain(setting_and_wait_errors())
        .collect::<Vec<_>>();
        let mut codes: Vec<&str> = all.iter().map(InstallError::code).collect();
        for e in &all {
            assert!(e.to_string().starts_with(e.code()), "{e}");
        }
        codes.dedup();
        assert_eq!(codes.len(), all.len(), "codes are distinct");
    }

    #[test]
    fn a_refused_release_says_what_to_do() {
        let text = |e: InstallError| e.to_string();
        assert_eq!(
            text(InstallError::NotHeld {
                tenant: 4,
                released: None
            }),
            "ZN-M132: tenant 4 is not held: there is no hold to release"
        );
        assert_eq!(
            text(InstallError::NotHeld {
                tenant: 4,
                released: Some(("ops on box".into(), "2026-12-16 05:00:00+00".into())),
            }),
            "ZN-M132: the hold of tenant 4 was already released by ops on box at \
             2026-12-16 05:00:00+00; the next install run moves it (zn migrate, or the server's \
             start)"
        );
        assert!(
            text(InstallError::ReleaseNotNow {
                tenant: 4,
                why: NotNow::RunUnderWay
            })
            .ends_with("release it once the run has ended")
        );
        assert!(
            text(InstallError::ContractHeld {
                release: 2,
                tenants: vec![4],
            })
            .ends_with("release each hold first (zn tenant release <host> --reason <text>)")
        );
        assert_eq!(
            text(InstallError::ReleaseNotNow {
                tenant: 4,
                why: NotNow::NotMigrated
            }),
            "ZN-M134: the hold of tenant 4 cannot be released yet: this database lacks the \
             framework migration install-0006-hold-release that records releases; run zn migrate \
             first"
        );
    }

    /// One of each refusal of a hold release.
    fn release_errors() -> [InstallError; 3] {
        [
            InstallError::NotHeld {
                tenant: 3,
                released: None,
            },
            InstallError::ReleaseText {
                what: "reason",
                chars: 0,
            },
            InstallError::ReleaseNotNow {
                tenant: 3,
                why: NotNow::RunUnderWay,
            },
        ]
    }

    // ── the relaxed columns' refusals ──

    /// One of each refusal of a relax.
    fn relax_errors() -> [InstallError; 3] {
        [
            InstallError::LockNotHeld,
            InstallError::RelaxBeforeView {
                release: 3,
                columns: vec!["t.c".into()],
                cause: RelaxCause::Unmarked { unfinished: false },
            },
            InstallError::RelaxClock {
                wait_ms: 30_000,
                rounds: 8,
            },
        ]
    }

    #[test]
    fn a_refused_relax_names_its_cause_and_what_to_do() {
        let refused = |cause| {
            InstallError::RelaxBeforeView {
                release: 7,
                columns: vec![
                    "contacts_contact.phone".into(),
                    "contacts_contact.city".into(),
                ],
                cause,
            }
            .to_string()
        };
        let head = "ZN-M162: this release makes contacts_contact.phone, contacts_contact.city \
                    nullable, but ";
        let unmarked = refused(RelaxCause::Unmarked { unfinished: false });
        assert!(unmarked.starts_with(head), "{unmarked}");
        assert!(
            unmarked.contains("the newest release (7) was not recorded by a framework"),
            "{unmarked}"
        );
        assert!(
            unmarked.ends_with(
                "deploy the framework alone first (zn migrate with the modules \
                                installed now, then every server on it), then run this release"
            ),
            "{unmarked}"
        );
        let unfinished = refused(RelaxCause::Unmarked { unfinished: true });
        assert!(unfinished.starts_with(head), "{unfinished}");
        assert!(
            unfinished.contains(
                "the newest release (7) is an expand a framework without the \
                                 relaxed-column view stopped part way"
            ),
            "{unfinished}"
        );
        assert!(
            unfinished.ends_with("once no older release serves, run this one with --contract"),
            "{unfinished}"
        );
        let older = refused(RelaxCause::OlderServers { connections: 2 });
        assert!(older.starts_with(head), "{older}");
        assert!(
            older.contains("2 connection(s) of servers without the relaxed-column view are open"),
            "{older}"
        );
        assert!(
            older.ends_with("roll every server onto this framework, then run this release"),
            "{older}"
        );
        assert_ne!(unmarked, unfinished);
    }

    #[test]
    fn a_relax_wait_the_clock_never_passed_is_m163() {
        let e = InstallError::RelaxClock {
            wait_ms: 30_000,
            rounds: 8,
        };
        assert_eq!(e.code(), "ZN-M163");
        assert_eq!(
            e.to_string(),
            "ZN-M163: the database clock did not pass the relax wait of 30000 ms after the record \
             of the columns made nullable, read 8 times; nothing was dropped, check the database \
             host's clock and run again"
        );
    }

    #[test]
    fn a_statement_off_the_locked_backend_says_to_connect_directly() {
        let text = InstallError::LockNotHeld.to_string();
        assert!(
            text.starts_with("ZN-M166: the database backend that answered does not hold"),
            "{text}"
        );
        assert!(
            text.ends_with("directly or through a pooler in session mode"),
            "{text}"
        );
    }

    #[test]
    fn repeated_numbers_name_the_field_and_the_count_or_that_counting_failed() {
        let counted = InstallError::NumberedDuplicates {
            field: "demo:item.number".to_owned(),
            count: Some(4),
            tenants: vec![(1, 3), (2, 1)],
        }
        .to_string();
        assert!(
            counted.starts_with(
                "ZN-H819: the numbered field demo:item.number holds 4 number(s) more than once"
            ),
            "{counted}"
        );
        let failed = InstallError::NumberedDuplicates {
            field: "demo:item.number".to_owned(),
            count: None,
            tenants: vec![],
        }
        .to_string();
        assert!(
            failed.starts_with(
                "ZN-H819: the numbered field demo:item.number holds a number more than once \
                 (counting them failed), so its unique index cannot be built"
            ),
            "{failed}"
        );
        assert!(failed.ends_with("then run again"), "{failed}");
        assert!(
            !counted.contains("(1, 3)"),
            "no tenant in the text: {counted}"
        );
    }

    #[test]
    fn a_tenant_held_for_repeated_numbers_names_the_field_and_its_count() {
        let held = InstallError::NumbersHeld {
            field: "demo:item.number".to_owned(),
            count: 2,
        };
        assert_eq!(held.code(), "ZN-H819");
        let text = held.to_string();
        assert!(
            text.starts_with(
                "ZN-H819: this tenant's records hold 2 number(s) of the numbered field \
                 demo:item.number more than once"
            ),
            "{text}"
        );
        assert!(text.ends_with("a run builds the index"), "{text}");
    }

    /// The settings' errors, and the install's wait for delete jobs (`ZN-M096`).
    fn setting_and_wait_errors() -> Vec<InstallError> {
        vec![
            InstallError::PageRows { given: "0".into() },
            InstallError::PageLock { given: "0".into() },
            InstallError::ComputeMs { given: "0".into() },
            InstallError::PageBudget { given: "0".into() },
            InstallError::DeleteJobs {
                tenants: vec![1],
                stuck: vec![],
                steps: vec![],
                in_part: false,
                waited_ms: 0,
            },
            InstallError::CascadeWaitMs { given: "x".into() },
            InstallError::Frozen {
                model: "m".into(),
                target: "t".into(),
                checked: vec![],
            },
        ]
    }

    #[test]
    fn a_contract_refused_for_delete_jobs_names_the_first_tenants() {
        let text = |n: i64| {
            InstallError::ContractJobs {
                release: None,
                tenants: (1..=n).collect(),
                new_target: false,
                waited_ms: 0,
            }
            .to_string()
        };
        let one = text(1);
        assert!(
            one.starts_with("ZN-M091: the contract cannot run while tenant(s) 1 have"),
            "{one}"
        );
        assert!(one.contains("nothing was changed"), "{one}");
        let many = text(12);
        assert!(
            many.contains("tenant(s) 1, 2, 3, 4, 5, 6, 7, 8, 9, 10 and 2 more have"),
            "{many}"
        );
    }

    #[test]
    fn a_contract_refused_under_the_lock_names_the_release_and_what_to_run() {
        let text = |tenants: Vec<i64>, new_target: bool| {
            InstallError::ContractJobs {
                release: Some(7),
                tenants,
                new_target,
                waited_ms: 0,
            }
            .to_string()
        };
        // Asked for: the release's contract steps did not run; --contract again or without it.
        let asked = text(vec![3], false);
        assert!(
            asked.starts_with(
                "ZN-M091: the contract of release 7 cannot run while tenant(s) 3 have"
            ),
            "{asked}"
        );
        assert!(asked.contains("its contract steps did not run"), "{asked}");
        assert!(asked.contains("or run without --contract"), "{asked}");
        let deadline = text(vec![], false);
        assert!(
            deadline.contains("release 7 cannot run while a delete job moves into its checking"),
            "{deadline}"
        );
        // A new target: nothing changed, the pending release serves, and running without
        // --contract is no way out (it runs the same contract first).
        let first = text(vec![3, 4], true);
        assert!(
            first.starts_with(
                "ZN-M091: a new target first runs the contract of release 7, which cannot run \
                 while tenant(s) 3, 4 have"
            ),
            "{first}"
        );
        assert!(
            first.contains("nothing was changed and release 7 stays expanded and serves"),
            "{first}"
        );
        assert!(first.ends_with("GET /api/v1/jobs/{id})"), "{first}");
        assert!(!first.contains("--contract"), "{first}");
        let in_flight = text(vec![], true);
        assert!(
            in_flight.contains("which cannot run while a delete job moves into its checking phase"),
            "{in_flight}"
        );
    }

    #[test]
    fn a_refusal_for_delete_jobs_says_how_long_the_run_waited() {
        let waits = |ms| crate::cascade::CascadeWaits {
            waited_ms: ms,
            refused: 1,
        };
        let refusal = InstallError::ContractJobs {
            release: Some(7),
            tenants: vec![3],
            new_target: true,
            waited_ms: 0,
        };
        // Nothing waited: nothing said.
        assert!(!refusal.to_string().contains("waited"));
        // Each half adds what it owns.
        let text = refusal
            .with_waits(waits(1_200))
            .with_waits(waits(34))
            .to_string();
        assert!(
            text.ends_with("(the run waited 1234 ms for delete jobs)"),
            "{text}"
        );
        let data = InstallError::DeleteJobs {
            tenants: vec![1],
            stuck: vec![],
            steps: vec![],
            in_part: false,
            waited_ms: 0,
        }
        .with_waits(waits(900_000))
        .to_string();
        assert!(
            data.starts_with("ZN-M096: ")
                && data.ends_with("(the run waited 900000 ms for delete jobs)"),
            "{data}"
        );
        // Any other error is unchanged.
        let other = InstallError::CascadeWaitMs { given: "x".into() };
        assert_eq!(
            other.to_string(),
            InstallError::CascadeWaitMs { given: "x".into() }
                .with_waits(waits(5))
                .to_string()
        );
    }

    #[test]
    fn a_contract_refused_for_tenants_behind_names_them_and_the_way_out() {
        let text = |tenants: Vec<i64>, new_target: bool| {
            InstallError::ContractBehind {
                release: 7,
                tenants,
                new_target,
            }
            .to_string()
        };
        let first = text(vec![3, 4], true);
        assert!(
            first.starts_with(
                "ZN-M091: a new target first runs the contract of release 7, which cannot run \
                 while tenant(s) 3, 4 have not finished its data steps"
            ),
            "{first}"
        );
        assert!(
            first.contains("nothing was changed and release 7 stays expanded and serves"),
            "{first}"
        );
        assert!(
            first.ends_with("so those tenants move, then deploy the new one"),
            "{first}"
        );
        assert!(!first.contains("--contract"), "{first}");
        let asked = text((1..=12).collect(), false);
        assert!(
            asked.starts_with(
                "ZN-M091: the contract of release 7 cannot run while tenant(s) 1, 2, 3, 4, 5, \
                 6, 7, 8, 9, 10 and 2 more have not finished its data steps"
            ),
            "{asked}"
        );
        assert!(
            asked.ends_with(
                "Run zn migrate without --contract once any delete jobs they have end (GET \
                 /api/v1/jobs/{id}), so those tenants move, then contract"
            ),
            "{asked}"
        );
        // Not a refusal for delete jobs waited for: no time is added or said.
        let waited = InstallError::ContractBehind {
            release: 7,
            tenants: vec![3],
            new_target: true,
        }
        .with_waits(crate::cascade::CascadeWaits {
            waited_ms: 500,
            refused: 0,
        })
        .to_string();
        assert!(!waited.contains("waited"), "{waited}");
    }

    // ── a target the database no longer serves | #986, #265 ──

    #[test]
    fn a_target_too_old_or_on_a_newer_database_has_its_code_and_a_way_on() {
        let refused = [
            (
                InstallError::TooOld {
                    modules: vec!["shop".into()],
                },
                "ZN-M085",
                "lowers the version of shop and is not the release before",
            ),
            (
                InstallError::NewerFramework(crate::newer::Newer {
                    ids: vec!["later-0001-x".into()],
                    cause: crate::newer::NewerCause::Target,
                }),
                "ZN-M114",
                "does not know: later-0001-x",
            ),
        ];
        for (e, code, named) in refused {
            let text = e.to_string();
            assert_eq!(e.code(), code);
            assert!(text.starts_with(&format!("{code}: ")), "{text}");
            assert!(text.contains(named), "{text}");
            assert!(text.contains("zn migrate --downgrade"), "{text}");
        }
    }
}
