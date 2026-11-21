//! The metadata engine: loads module manifests into a registry, validates them, and compiles filters
//! and access rules into the query model of `zn-sql`.

pub mod check;
pub mod compile;
pub mod filter;
pub mod manifest;
pub mod physical;
pub mod registry;
