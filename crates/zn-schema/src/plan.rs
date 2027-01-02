//! What the planner produces: ordered steps with risk levels, the catalog changes to record once the
//! steps have run, and the findings that explain why a plan was refused.

use std::collections::BTreeSet;
use std::fmt;

use zn_engine::check::{Finding, Severity};
use zn_engine::manifest::Manifest;
use zn_engine::physical::{Catalog, FieldKey, ModelKey, ObjectKind, object_name};
use zn_sql::Ident;
use zn_sql::ddl::{self, AppRole, DdlOp};

use crate::loose::Loose;
use crate::modules::Held;

/// `lock_timeout` every plan runs with (`docs/decisions.md` section 5); the executor retries on timeout.
pub const LOCK_TIMEOUT_MS: u32 = 3000;

/// What the planner compares: the installed state and the manifests to install.
#[derive(Debug, Clone, Copy)]
pub struct PlanInput<'a> {
    /// Manifests as installed now (empty for a fresh database).
    pub installed: &'a [Manifest],
    /// Physical names recorded when the installed tables and fields were created.
    pub catalog: &'a Catalog,
    /// Manifests to install: every module of the installation, not only the changed ones.
    pub target: &'a [Manifest],
    /// Stable ids the lockfiles mark retired (`zn retire`); never reused.
    pub retired: &'a Retired,
    /// The application role (no superuser, no `BYPASSRLS`) granted DML on every table the plan
    /// creates, and use of its id sequence.
    pub app_role: &'a AppRole,
    /// The indexes for declared paths the database holds ([`PathIndex`]; empty for a fresh
    /// database). `None` plans none of them, as the planner did before they existed: only to plan a
    /// release recorded then again, so its contract still hashes to the plan it recorded.
    pub path_indexes: Option<&'a BTreeSet<PathIndex>>,
    /// The path indexes a release recorded in its state after its plan ran: only to plan a release
    /// recorded without its steps again (docs/decisions.md 5 "Indexes for declared paths", #985).
    /// Set, the plan creates only the wanted ones the release holds and drops only the installed
    /// ones it does not, so a path this planner learned to index since changes nothing. `None` for
    /// every plan that is not one made again.
    pub path_indexes_recorded: Option<&'a BTreeSet<PathIndex>>,
    /// `true` plans `file` fields as the planner did before they were references: a `jsonb`
    /// handle named after the field, with no key and no index of its own, and an installed handle
    /// left as it is. Only to plan a release a framework from before recorded again, so its
    /// contract still hashes to the plan it recorded (docs/decisions.md 7.8).
    pub older_files: bool,
    /// Every installed numbered field holds its unique index (docs/decisions.md 7.17 part 4): the
    /// install state says so from the release that built them (#573). `false` plans the index of
    /// each installed numbered field too, `IF NOT EXISTS`, so a field installed numbered before the
    /// planner built it gets it and one that has it plans a step the executor skips. A fresh
    /// database may pass either: nothing is installed.
    pub numbered_held: bool,
    /// How the plan makes id columns ([`Ids`], docs/decisions.md 5 "Ids generated always").
    pub ids: Ids,
    /// How the bridges among `target` are taken ([`Bridges`]).
    pub bridges: Bridges<'a>,
    /// The loose columns the newest release recorded ([`Loose`]).
    pub loose: &'a [Loose],
    /// Keeps every installed path index no declared path needs instead of dropping it in the
    /// contract phase: a downgrade by an older binary on a newer database, whose planner may not
    /// know the rule that made the index (docs/decisions.md 5 "An older binary on a newer
    /// database"). The installed state goes on listing them, so the newer binary finds them held.
    /// One whose field lost its bound is still dropped first in expand: a long value would make an
    /// insert fail.
    pub keep_path_indexes: bool,
}

/// How a plan takes the bridges that wait (docs/decisions.md 5 "A held bridge", #1083).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Bridges<'a> {
    /// Judged with [`crate::modules()`], from the bridges the newest release recorded as waiting
    /// (none for a release of a framework that did not know of them): only the active modules are
    /// planned, and nothing of a held bridge is retired.
    Judged(&'a [Held]),
    /// As the planner did before it knew of them: every module of `target` is planned, a waiting
    /// bridge like any other. Only to plan a release recorded without its steps again, by such a
    /// framework, so it hashes to the plan it recorded.
    AsListed,
}

/// How a plan makes the id columns of model tables (docs/decisions.md 5 "Ids generated always",
/// #754). The install executor says which, from the releases it plans from (`ids_always` of
/// `zn_schema_release`, written true by every release from #754 on).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ids {
    /// As the planner did before #754: new tables `GENERATED BY DEFAULT`, no step for an installed
    /// one. Only to plan a release a framework from before recorded again (its contract, or its
    /// expand resumed), so it hashes to the plan it recorded.
    Older,
    /// The installed state was recorded before #754: new tables generated always, and one
    /// [`Stage::IdsAlways`] step per installed model table of the target, so an unchanged target
    /// makes them so too.
    Adopt,
    /// The installed state's tables are generated always already: new tables generated always.
    Held,
}

/// What follows a descending column in a [`PathIndex`] name. It starts with a digit, which no
/// field name may (`ZN-E120`), so no column can be read as it.
pub const DESC_MARK: &str = "0desc";

/// The planner's index for a declared path or a default order no other index covers
/// (`zn_engine::paths`, docs/decisions.md section 5 "Indexes for declared paths"), named
/// `physical::ObjectKind::PathIndex`: `(tenant_id, columns...)`, a filter's `(column, id)` or an
/// order's terms then `id`. Keyed by its columns, which keep their names across renames, each with
/// its direction (`desc`: `DESC NULLS LAST`, as the compiler orders a descending term).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PathIndex {
    pub model: ModelKey,
    pub columns: Vec<PathColumn>,
}

/// One column of a [`PathIndex`] and whether it is descending.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PathColumn {
    pub column: Ident,
    pub desc: bool,
}

impl PathIndex {
    /// The index of a filter on `column`: `(column, id)`, or `(id)` for `id` itself.
    ///
    /// # Errors
    /// Never in practice: `id` is a valid identifier.
    pub fn filter(model: ModelKey, column: Ident) -> Result<Self, zn_sql::IdentError> {
        let id = Ident::new("id")?;
        let mut columns = Vec::with_capacity(2);
        let is_id = column == id;
        columns.push(PathColumn {
            column,
            desc: false,
        });
        if !is_id {
            columns.push(PathColumn {
                column: id,
                desc: false,
            });
        }
        Ok(Self { model, columns })
    }

    /// `<table>__<columns>__px`: the columns joined by `__`, a descending one followed by
    /// [`DESC_MARK`], a trailing ascending `id` left out (`demo_item__state__px`,
    /// `demo_item__ordered_at__0desc__number__px`). A column name is a field's or a system
    /// column's: it starts with a letter and never holds `__`, so every part between two `__` is a
    /// column or the mark, which starts with a digit, and two different keys never share a name.
    /// One too long is cut and ends in a 32-bit hash of the whole name (`zn_engine::physical`); a
    /// cut name that meets another's after hashing is refused like any name another relation holds
    /// (`ZN-M007`).
    ///
    /// # Errors
    /// The name is not a valid identifier.
    pub fn name(&self, table: &Ident) -> Result<Ident, zn_sql::IdentError> {
        let shown = match self.columns.split_last() {
            Some((last, rest))
                if last.column.as_str() == "id" && !last.desc && !rest.is_empty() =>
            {
                rest
            }
            _ => self.columns.as_slice(),
        };
        let subject: Vec<String> = shown
            .iter()
            .map(|c| {
                if c.desc {
                    format!("{}__{DESC_MARK}", c.column.as_str())
                } else {
                    c.column.as_str().to_owned()
                }
            })
            .collect();
        object_name(table, &subject.join("__"), ObjectKind::PathIndex)
    }

    /// The columns as a reader sees them: `ordered_at desc, number, id`.
    #[must_use]
    pub fn shown(&self) -> String {
        let terms: Vec<String> = self
            .columns
            .iter()
            .map(|c| {
                if c.desc {
                    format!("{} desc", c.column.as_str())
                } else {
                    c.column.as_str().to_owned()
                }
            })
            .collect();
        terms.join(", ")
    }
}

/// Stable ids explicitly retired, so their disappearance is intended rather than an unrecorded rename.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Retired {
    pub models: BTreeSet<ModelKey>,
    pub fields: BTreeSet<FieldKey>,
}

/// R0 metadata only; R1 scans or builds over existing rows without changing them; R2 changes data and
/// needs a human to approve the plan hash; R3 destroys data and also needs a typed confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Risk {
    R0,
    R1,
    R2,
    R3,
}

/// Expand runs before the new release starts; contract only after the old release has stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Phase {
    Expand,
    Contract,
}

/// Steps run grouped by stage, in this order, so every object exists before anything refers to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stage {
    /// A table with its primary key, identity sequence and forced row-level security, in one op.
    CreateTable,
    /// The planner's own index for a declared path on a column whose field lost its bound (a string
    /// max raised above 600 or removed): dropped before any check is relaxed, or a long value would
    /// make an insert fail while the old release still serves.
    DropUnboundIndex,
    AddColumn,
    AlterColumn,
    Comment,
    Check,
    ForeignKey,
    Validate,
    Index,
    /// An installed model table's id made generated always (`ALTER ... SET GENERATED ALWAYS`,
    /// metadata only, [`Ids::Adopt`]).
    IdsAlways,
    /// Contract: the old release may still insert relying on the default.
    DropDefault,
    /// Contract: foreign keys of retired fields, so a retired value never blocks or cascades a delete.
    DropForeignKey,
    DropIndex,
}

impl Stage {
    /// Every stage is named: a recorded step holds its stage, never its phase, so one left out
    /// would run in the wrong phase (docs/decisions.md 5 "The install executor", #985).
    #[must_use]
    pub fn phase(self) -> Phase {
        match self {
            Self::CreateTable
            | Self::DropUnboundIndex
            | Self::AddColumn
            | Self::AlterColumn
            | Self::Comment
            | Self::Check
            | Self::ForeignKey
            | Self::Validate
            | Self::Index
            | Self::IdsAlways => Phase::Expand,
            Self::DropDefault | Self::DropForeignKey | Self::DropIndex => Phase::Contract,
        }
    }
}

/// One DDL operation with why it is needed and what it risks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub op: DdlOp,
    pub stage: Stage,
    pub phase: Phase,
    pub risk: Risk,
    /// The model or field the step serves: `crm:lead` or `crm:lead.name`.
    pub subject: String,
    pub reason: String,
}

impl Step {
    /// One line for humans and for the script: `expand R0 crm:lead: new model`.
    #[must_use]
    pub fn note(&self) -> String {
        let phase = match self.phase {
            Phase::Expand => "expand",
            Phase::Contract => "contract",
        };
        format!("{phase} {:?} {}: {}", self.risk, self.subject, self.reason)
    }
}

/// A change to record in the installed catalog after the steps have run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogChange {
    AddTable {
        model: ModelKey,
        table: Ident,
    },
    /// For a `ref_many` field the name is its link table.
    AddColumn {
        field: FieldKey,
        column: Ident,
    },
    /// The table keeps its name; only the model id changes.
    RenameModel {
        model: ModelKey,
        from: String,
        to: String,
    },
    /// The column keeps its name; only the field name changes.
    RenameField {
        field: FieldKey,
        from: String,
        to: String,
    },
    /// The table stays (soft drop) until an approved purge.
    RetireModel {
        model: ModelKey,
    },
    /// The column stays (soft drop) until an approved purge.
    RetireField {
        field: FieldKey,
    },
    /// An index for a declared path was planned.
    AddPathIndex(PathIndex),
    /// An index for a declared path is no longer needed; it is dropped in the contract phase.
    DropPathIndex(PathIndex),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub lock_timeout_ms: u32,
    /// Ordered by stage: expand steps first, then contract steps.
    pub steps: Vec<Step>,
    pub catalog: Vec<CatalogChange>,
    pub warnings: Vec<Finding>,
    /// Target modules that are dev builds (files switched off in `module.ts`), sorted. Such a plan is
    /// applied only to a dev database (docs/decisions.md section 5); see [`Plan::has_disabled`].
    pub disabled: Vec<String>,
    /// The loose columns once the plan has run, for the release to record. Not part of the script,
    /// so not of its hash.
    pub loose: Vec<Loose>,
}

impl Plan {
    /// The highest risk of any step; R0 for an empty plan.
    #[must_use]
    pub fn risk(&self) -> Risk {
        self.steps.iter().map(|s| s.risk).max().unwrap_or(Risk::R0)
    }

    /// The steps of one phase as a script, each preceded by its note: the text a plan's SHA-256
    /// covers. Expand runs before the new release starts and contract only after the old one
    /// stopped, so the two are never one script. It leaves out the concurrent lock wait, an
    /// operator setting that must never change a plan's hash; run [`Plan::psql_script`] instead.
    #[must_use]
    pub fn script(&self, phase: Phase) -> String {
        self.render(phase, None)
    }

    /// Whether a target module is a dev build. The install executor refuses such a plan on a database
    /// that is not marked as a dev database (docs/decisions.md section 5).
    #[must_use]
    pub fn has_disabled(&self) -> bool {
        !self.disabled.is_empty()
    }

    /// [`Plan::script`] to run with `psql -v ON_ERROR_STOP=1` (or a failed statement is skipped
    /// silently): each step that cannot run in a transaction waits for its locks up to `concurrent`
    /// (`ZN_INSTALL_CONCURRENT_LOCK_MS`) and the plan's `lock_timeout` is set again after it, as the
    /// install executor runs it (decisions 5 "Concurrent steps wait longer"). No framework path
    /// calls it yet (`zn plan` prints the steps, not a script): it is the form an operator who
    /// applies a plan by hand with `psql` must run, kept beside [`Plan::script`] and tested so the
    /// two never drift and the hashed text never carries an operator setting.
    #[must_use]
    pub fn psql_script(&self, phase: Phase, concurrent: zn_sql::control::ConcurrentLock) -> String {
        self.render(phase, Some(concurrent.millis()))
    }

    fn render(&self, phase: Phase, concurrent_lock_ms: Option<u32>) -> String {
        let steps: Vec<&Step> = self.steps.iter().filter(|s| s.phase == phase).collect();
        let notes: Vec<String> = steps.iter().map(|s| s.note()).collect();
        ddl::script(
            self.lock_timeout_ms,
            concurrent_lock_ms,
            notes
                .iter()
                .map(String::as_str)
                .zip(steps.iter().map(|s| &s.op)),
        )
    }
}

/// The plan was refused. Holds every finding (errors and warnings), never only the first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanError {
    pub findings: Vec<Finding>,
}

impl PlanError {
    pub fn errors(&self) -> impl Iterator<Item = &Finding> {
        self.findings
            .iter()
            .filter(|f| f.severity == Severity::Error)
    }
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "schema plan refused with {} error(s)",
            self.errors().count()
        )?;
        for finding in self.errors() {
            write!(
                f,
                "\n{} {}{}: {}",
                finding.code, finding.module, finding.pointer, finding.message
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for PlanError {}

impl<'a> PlanInput<'a> {
    /// The input of a plan over a database this framework wrote: `file` fields as references, the
    /// installed numbered fields' indexes held, ids generated always, no bridge recorded as waiting,
    /// no loose column, and no index for a declared path. Every plan that is made to run sets [`PlanInput::path_indexes`]; the other fields
    /// differ from these only over a release of a framework from before
    /// (`PlanInput { ids, ..PlanInput::new(..) }`).
    #[must_use]
    pub const fn new(
        installed: &'a [Manifest],
        catalog: &'a Catalog,
        target: &'a [Manifest],
        retired: &'a Retired,
        app_role: &'a AppRole,
    ) -> Self {
        Self {
            installed,
            catalog,
            target,
            retired,
            app_role,
            path_indexes: None,
            path_indexes_recorded: None,
            older_files: false,
            numbered_held: true,
            ids: Ids::Held,
            bridges: Bridges::Judged(&[]),
            loose: &[],
            keep_path_indexes: false,
        }
    }
}
