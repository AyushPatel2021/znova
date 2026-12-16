//! What the planner produces: ordered steps with risk levels, the catalog changes to record once the
//! steps have run, and the findings that explain why a plan was refused.

use std::collections::BTreeSet;
use std::fmt;

use zn_engine::check::{Finding, Severity};
use zn_engine::manifest::Manifest;
use zn_engine::physical::{Catalog, FieldKey, ModelKey, ObjectKind, object_name};
use zn_sql::Ident;
use zn_sql::ddl::{self, AppRole, DdlOp};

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
}

/// The planner's `(tenant_id, column, id)` index for a declared filter or sort path no other index
/// covers (`zn_engine::paths`, docs/decisions.md section 5 "Indexes for declared paths"), named
/// `physical::ObjectKind::PathIndex`. Keyed by the column, which keeps its name across renames, and
/// the direction: `desc` keeps the column `DESC NULLS LAST` for a descending default order.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PathIndex {
    pub model: ModelKey,
    pub column: Ident,
    pub desc: bool,
}

impl PathIndex {
    /// `<table>__<column>__px`, or `<table>__<column>__desc__px` for a descending one (a field name
    /// never holds `__`, so neither can be another column's name).
    ///
    /// # Errors
    /// The name is not a valid identifier.
    pub fn name(&self, table: &Ident) -> Result<Ident, zn_sql::IdentError> {
        let subject = if self.desc {
            format!("{}__desc", self.column.as_str())
        } else {
            self.column.as_str().to_owned()
        };
        object_name(table, &subject, ObjectKind::PathIndex)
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
    /// Contract: the old release may still insert relying on the default.
    DropDefault,
    /// Contract: foreign keys of retired fields, so a retired value never blocks or cascades a delete.
    DropForeignKey,
    DropIndex,
}

impl Stage {
    #[must_use]
    pub fn phase(self) -> Phase {
        match self {
            Self::DropDefault | Self::DropForeignKey | Self::DropIndex => Phase::Contract,
            _ => Phase::Expand,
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
}

impl Plan {
    /// The highest risk of any step; R0 for an empty plan.
    #[must_use]
    pub fn risk(&self) -> Risk {
        self.steps.iter().map(|s| s.risk).max().unwrap_or(Risk::R0)
    }

    /// The steps of one phase as a `psql` script, each preceded by its note. Expand runs before the
    /// new release starts and contract only after the old one stopped, so the two are never one
    /// script. Apply with `psql -v ON_ERROR_STOP=1`, or a failed statement is skipped silently.
    #[must_use]
    pub fn script(&self, phase: Phase) -> String {
        let steps: Vec<&Step> = self.steps.iter().filter(|s| s.phase == phase).collect();
        let notes: Vec<String> = steps.iter().map(|s| s.note()).collect();
        ddl::script(
            self.lock_timeout_ms,
            notes
                .iter()
                .map(String::as_str)
                .zip(steps.iter().map(|s| &s.op)),
        )
    }

    /// Whether a target module is a dev build. The install executor refuses such a plan on a database
    /// that is not marked as a dev database (docs/decisions.md section 5).
    #[must_use]
    pub fn has_disabled(&self) -> bool {
        !self.disabled.is_empty()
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
