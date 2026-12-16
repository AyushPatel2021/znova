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
