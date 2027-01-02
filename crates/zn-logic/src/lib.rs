//! Module logic against stored records (docs/decisions.md 2.1, 2.2): the glue between the registry
//! (`zn-engine`), the logic engine (`zn-runtime`) and the database (`zn-sql`), shared by the server's
//! write path and the install executor. No HTTP and no SQL text: every statement is built from the
//! `zn-sql` query model.
//!
//! - [`load`]: the batch logic receives, the `depends` or `reads` paths of some rows as columns; a
//!   trusted framework read, or one cut to what the caller may read.
//! - [`values`] and [`json`]: values between the database, batch columns and logic's JSON, checked
//!   like an API write on the way back; [`calendar`] for dates and instants.
//! - [`runtime`]: each module's bundle compiled once and loaded per (tenant, module) on first use.
//! - [`plan`]: calls grouped by (model, declaring module, function) and what watches each path.
//! - [`prepare`] (function defaults and computes before an insert) and [`effects`] (recomputes and
//!   logic constraints after a write).
#![forbid(unsafe_code)]

pub mod calendar;
pub mod decimal;
pub mod effects;
pub mod error;
pub mod formula;
pub mod json;
pub mod load;
pub mod plan;
pub mod prepare;
pub mod runtime;
pub mod values;
// Appended: money values checked in Rust (docs/decisions.md 7.20 part 4).
pub mod money;

pub mod mixed;

pub use effects::{Broken, Change, Effects, Halving};
pub use error::LogicFault;
pub use load::{Loader, NewRow, Tree, Trusted, Visible};
pub use plan::{Group, Plan, StoredColumns};
pub use prepare::{Create, prepare};
pub use runtime::{Runtime, SettleStats};

// Appended: the logic input limit setting (RT-5).
pub use runtime::InputBytes;

// Appended: what an outside write's logic loads read as gone while a delete job deletes (#833).
mod hide;

// Appended: the settle before a delete (docs/decisions.md 2.3 "Writes in runs").
pub use effects::{Filled, Only, delete_sets_off};

// Appended: the rows a delete may not reach (docs/decisions.md 2.2 "Locked records").
pub use effects::{Kept, Reached, delete_reaches, written_lock};

/// Whether this process runs as the mutant `name`.
pub fn zz(name: &str) -> bool {
    std::env::var("ZZ_MUT").is_ok_and(|m| m == name || (m == "before" && ZZ_BEFORE.contains(&name)))
}

/// The switches that together make the code of before #998, for the measurement.
const ZZ_BEFORE: [&str; 11] = [
    "weak-run",
    "weak-page",
    "step-over-unlocked",
    "step-children-unlocked",
    "no-emptied-tags",
    "unlocked-create",
    "no-id-read",
    "no-first-lock",
    "weak-action",
    "no-filled-date",
    "plain-update",
];
