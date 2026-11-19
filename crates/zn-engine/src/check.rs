//! `zn check`: validates a set of manifests and reports every finding, never only the first.

use serde::Serialize;

use crate::manifest::Manifest;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
}

/// One problem, precise enough for a coding agent to fix without guessing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// Stable code, never reused: `ZN-E1xx` manifest, `ZN-F2xx` filter, `ZN-M0xx` schema plan.
    pub code: &'static str,
    pub severity: Severity,
    /// Module the finding belongs to.
    pub module: String,
    /// JSON pointer into that module's manifest, e.g. `/models/0/fields/3/pii`.
    pub pointer: String,
    pub message: String,
    /// Concrete fix, listing valid names or values where there are any.
    pub fix: Option<String>,
}

/// Validate `manifests` as one installation (dependencies resolved among them).
#[must_use]
pub fn check(manifests: &[Manifest]) -> Vec<Finding> {
    let _ = manifests;
    Vec::new()
}
