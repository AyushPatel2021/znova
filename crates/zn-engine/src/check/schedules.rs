//! Module schedules against the registry (docs/decisions.md "Jobs and schedules"): the run-as role
//! must read the model and every model a read path passes through, the filter must compile under that
//! role's read access (a schedule filters only on what its role may read, like any caller), and the
//! read paths follow the rules of every logic path.

use super::filters::{check_ctx, finding};
use super::logic::paths;
use super::{Finding, code};
use crate::compile::{Access, Compiler};
use crate::registry::{Operation, Registry, RoleSet, Schedule};

pub(super) fn check(reg: &Registry, findings: &mut Vec<Finding>) {
    let ctx = check_ctx();
    for s in reg.schedules() {
        let Some(model) = s.model.and_then(|m| reg.get(m)) else {
            continue;
        };
        let module = s.origin.module.as_str();
        let at = &s.origin.pointer;
        let role = reg.role_at(s.run_as).map_or("", |r| r.id.as_str());
        let roles = reg.role_set([role]);
        let mut compiler = Compiler::new(reg, &ctx);
        match compiler.scope(model.handle(), &roles, Operation::Read, s.filter.as_ref()) {
            Ok(Access::Allow(_)) => {}
            Ok(Access::Deny) => {
                findings.push(cannot_read(
                    module,
                    &format!("{at}/run_as"),
                    role,
                    &model.id,
                ));
                continue;
            }
            Err(errors) => {
                let fat = format!("{at}/filter");
                findings.extend(errors.into_iter().map(|e| finding(e, module, &fat)));
            }
        }
        paths(
            reg,
            model,
            module,
            &s.reads,
            &format!("{at}/reads"),
            true,
            findings,
        );
        reads_readable(reg, s, &roles, role, findings);
    }
}

fn cannot_read(module: &str, at: &str, role: &str, model: &str) -> Finding {
    Finding::error(
        code::SCHEDULE_ROLE,
        module,
        at,
        format!("role {role:?} cannot read {model:?}, so the schedule would see no record"),
    )
    .fix(format!(
        "grant {role} read on {model} in security.ts, or run the schedule as a role that has it"
    ))
}

/// Every model a read path passes through must be readable by the role, as for an action's caller.
fn reads_readable(
    reg: &Registry,
    s: &Schedule,
    roles: &RoleSet,
    role: &str,
    findings: &mut Vec<Finding>,
) {
    let Some(start) = s.model.and_then(|m| reg.get(m)) else {
        return;
    };
    for (j, path) in s.reads.iter().enumerate() {
        let mut at = start;
        for part in path.split('.') {
            let Some(next) = at
                .field(part)
                .and_then(|f| f.target)
                .and_then(|t| reg.get(t))
            else {
                break;
            };
            if !next.allows(roles, Operation::Read) {
                let pointer = format!("{}/reads/{j}", s.origin.pointer);
                findings.push(cannot_read(&s.origin.module, &pointer, role, &next.id));
                break;
            }
            at = next;
        }
    }
}
