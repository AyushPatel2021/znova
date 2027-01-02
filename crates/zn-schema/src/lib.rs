//! Schema planner: compares the installed manifests with new ones and produces ordered, lock-safe
//! DDL operations (rendered by `zn-sql::ddl`) with a risk level for each.
//!
//! The plan only expands: new tables, columns, checks, foreign keys and indexes, each added in the
//! form that holds the weakest lock (`NOT VALID` then `VALIDATE`, `CONCURRENTLY`). Renames change no
//! DDL; vanished models and fields are retired (soft drop). A change that would need a data migration
//! or an in-place type change refuses the plan with a `ZN-M0xx` finding that says what to do instead.
//! Every physical name comes from `zn_engine::physical`.

pub mod code;
mod column;
mod constraint;
mod diff;
mod field;
mod held_keys;
mod inventory;
mod loose;
pub mod modules;
mod names;
mod objects;
mod path_index;
mod plan;
mod planner;
mod record;
mod retire;

pub use held_keys::{HeldKey, held_keys};
pub use loose::Loose;
pub use modules::{Declared, Held, Kept, Modules, Recorded, dev_builds, modules};
pub use record::{current_id, installed_after};

pub use plan::{
    Bridges, CatalogChange, DESC_MARK, Ids, LOCK_TIMEOUT_MS, PathColumn, PathIndex, Phase, Plan,
    PlanError, PlanInput, Retired, Risk, Stage, Step,
};

/// Plans the DDL that takes the database from `input.installed` to `input.target`.
///
/// # Errors
/// Every finding at once when any of them is an error; warnings alone end up in [`Plan::warnings`].
pub fn plan(input: &PlanInput<'_>) -> Result<Plan, PlanError> {
    planner::plan(input)
}
