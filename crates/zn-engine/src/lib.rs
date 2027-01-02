//! The metadata engine: loads module manifests into a registry, validates them, and compiles filters
//! and access rules into the query model of `zn-sql`, and says how values cross into module logic.

pub mod check;
pub mod compile;
pub mod cron;
pub mod encoding;
pub mod filter;
pub mod manifest;
pub mod paths;
pub mod physical;
pub mod registry;
// Appended: the view types registry (docs/decisions.md 4.2 part 11.4).
pub mod view_types;
// Appended: the views pipeline (docs/decisions.md 4.4): ids, the element policy, the merge of patches,
// and the components registry.
pub mod view_components;
pub mod views;
// Appended: the write check of money (docs/decisions.md 7.20 part 4).
pub mod money;
// Appended: where an opened screen appears (docs/decisions.md 4.5).
pub mod targets;
// Appended: the options of each view kind (docs/decisions.md 4.2 part 12).
pub mod view_options;
// Appended: which fields a caller may read, the one answer every channel asks (docs/decisions.md section 7).
pub mod rights;
