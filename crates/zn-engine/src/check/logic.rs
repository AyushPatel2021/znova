//! Field paths logic receives, checked against the registry: logic constraint `depends`, action
//! `reads`, and what every logic path (compute `depends` too) may reach. Logic never receives a secret
//! (CLAUDE.md rule 11) or a file field (files go through the files service), and an action on no
//! records has no rows to read fields of.

use super::models::{Walk, walk};
use super::{Finding, code};
use crate::manifest::{Constraint, FieldKind, Records};
use crate::registry::{Model, Registry};

pub(super) fn check(reg: &Registry, findings: &mut Vec<Finding>) {
    for model in reg.models() {
        let owner = model.origin.module.as_str();
        let base = &model.origin.pointer;
        for (k, constraint) in model.constraints.iter().enumerate() {
            if let Constraint::Logic { depends, .. } = constraint {
                let at = format!("{base}/constraints/{k}/depends");
                if depends.is_empty() {
                    // It could read nothing and would never be checked again after a create.
                    findings.push(
                        Finding::error(
                            code::COMPUTE_DEPENDS,
                            owner,
                            at,
                            "a logic constraint depends on no field",
                        )
                        .fix("list the field paths the rule reads; a change to one checks the row again"),
                    );
                    continue;
                }
                paths(reg, model, owner, depends, &at, true, findings);
            }
        }
        for action in &model.actions {
            let at = format!("{}/reads", action.origin.pointer);
            if action.records == Records::NoRecords && !action.reads.is_empty() {
                findings.push(
                    Finding::error(
                        code::COMPUTE_DEPENDS,
                        owner,
                        at,
                        format!(
                            "action {:?} runs on no records, so it reads no fields",
                            action.name
                        ),
                    )
                    .fix("remove reads, or set records to one or many"),
                );
                continue;
            }
            paths(reg, model, owner, &action.reads, &at, true, findings);
        }
        for field in model.fields() {
            if let Some(compute) = &field.compute {
                let at = format!("{}/compute/depends", field.origin.pointer);
                // Unresolved compute paths are reported by `models`; only what they reach is checked here.
                paths(
                    reg,
                    model,
                    &field.origin.module,
                    &compute.depends,
                    &at,
                    false,
                    findings,
                );
            }
        }
    }
}

/// Check each path as module `viewer` sees it; `resolve`: also report paths that do not resolve.
pub(super) fn paths(
    reg: &Registry,
    model: &Model,
    viewer: &str,
    paths: &[String],
    at: &str,
    resolve: bool,
    findings: &mut Vec<Finding>,
) {
    for (j, path) in paths.iter().enumerate() {
        let at = format!("{at}/{j}");
        let (code, message, fix) = match walk(reg, model, path, viewer) {
            Walk::Field(f) if f.secret => (
                code::SECRET_MISUSE,
                format!("{path:?} is secret, and logic never receives secrets"),
                "read a field that is not secret".to_owned(),
            ),
            Walk::Field(f) if matches!(f.kind, FieldKind::File { .. }) => (
                code::COMPUTE_DEPENDS,
                format!("{path:?} is a file field, which logic cannot read"),
                "read the file's metadata fields, or handle files in the files service".to_owned(),
            ),
            Walk::Bad(why) if resolve => (
                code::COMPUTE_DEPENDS,
                format!("{path:?}: {why}"),
                format!(
                    "use a field path of {:?}, e.g. one of: {}",
                    model.id,
                    crate::compile::field_names(model)
                ),
            ),
            Walk::Field(_) | Walk::System | Walk::Broken | Walk::Bad(_) => continue,
        };
        findings.push(Finding::error(code, viewer, at, message).fix(fix));
    }
}
