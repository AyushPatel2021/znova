//! Field paths logic receives, checked against the registry: logic constraint `depends`, action
//! `reads`, and what every logic path (compute `depends` too) may reach. Logic never receives a secret
//! (CLAUDE.md rule 11) or a file field (files go through the files service), and an action on no
//! records has no rows to read fields of. What one entry prefetches is bounded (CLAUDE.md rule 18): at
//! most [`MAX_LOGIC_PATHS`] paths, each at most [`MAX_PATH_STEPS`] fields long (`ZN-E236`).

use super::models::{Walk, walk};
use super::{Finding, code};
use crate::manifest::{Constraint, FieldKind, Records};
use crate::registry::{Model, Registry};

/// Most paths one `depends` or `reads` list may name: each adds columns, or a nested read, to the
/// prefetch of every batch.
pub const MAX_LOGIC_PATHS: usize = 64;
/// Most fields one path may chain (`customer.company.country.code` is 4): each relation is one more
/// nested read of the batch.
pub const MAX_PATH_STEPS: usize = 4;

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
            // An action an extension adds reads as its declaring module sees the model.
            let declarer = action.origin.module.as_str();
            let at = format!("{}/reads", action.origin.pointer);
            if action.records == Records::NoRecords && !action.reads.is_empty() {
                findings.push(
                    Finding::error(
                        code::COMPUTE_DEPENDS,
                        declarer,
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
            paths(reg, model, declarer, &action.reads, &at, true, findings);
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
    if paths.len() > MAX_LOGIC_PATHS {
        findings.push(
            Finding::error(
                code::LOGIC_PATHS,
                viewer,
                at.to_owned(),
                format!(
                    "{} field paths, over the {MAX_LOGIC_PATHS} one entry may prefetch",
                    paths.len()
                ),
            )
            .fix("read fewer fields, or split the work into entries that each need fewer"),
        );
    }
    for (j, path) in paths.iter().enumerate() {
        let at = format!("{at}/{j}");
        let steps = path.split('.').count();
        if steps > MAX_PATH_STEPS {
            findings.push(
                Finding::error(
                    code::LOGIC_PATHS,
                    viewer,
                    at,
                    format!("{path:?} chains {steps} fields, over the {MAX_PATH_STEPS} a path may"),
                )
                .fix("store the far value on a nearer record with a compute, and read that"),
            );
            continue;
        }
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
