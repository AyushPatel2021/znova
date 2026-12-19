//! Module schedules against the registry (docs/decisions.md "Jobs and schedules"): the run-as role
//! must read the model and every model a read path passes through, the filter must compile under that
//! role's read access (a schedule filters only on what its role may read, like any caller), and the
//! read paths follow the rules of every logic path.

use super::filters::{check_ctx, finding};
use super::logic::paths;
use super::{Finding, code};
use crate::compile::{Access, Compiler};
use crate::filter::{CtxKey, Filter, FilterValue};
use crate::registry::{Model, Operation, Registry, RoleSet, Schedule};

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
        company_rules(reg, s, &roles, role, findings);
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

// ── Role runs have no current company | status Next 24.2 ──

/// A schedule runs as its role with no current company (decisions 2.3), so a read rule that names
/// `$ctx company` on its model, on a model its reads pass through, or on a parent they follow fails
/// closed without a word (decisions 2.3 "Role runs in every company": false when allowing, true under
/// an odd number of `not`s). A warning, like `ZN-E314` for a call's `runAs`. The models the filter's
/// paths cross are not walked: their rules are not part of the run's read scope, as for `ZN-E190`.
fn company_rules(
    reg: &Registry,
    s: &Schedule,
    roles: &RoleSet,
    role: &str,
    findings: &mut Vec<Finding>,
) {
    let Some(start) = s.model.and_then(|m| reg.get(m)) else {
        return;
    };
    let mut models = vec![start];
    for path in &s.reads {
        let mut at = start;
        for part in path.split('.') {
            let Some(next) = at
                .field(part)
                .and_then(|f| f.target)
                .and_then(|t| reg.get(t))
            else {
                break;
            };
            models.push(next);
            at = next;
        }
    }
    // Each chain is walked whole (at most `MAX_FOLLOW` parents), and each rule is reported once.
    let mut seen = Vec::new();
    for model in models {
        let mut at = Some(model);
        for _ in 0..=crate::compile::MAX_FOLLOW {
            let Some(m) = at else { break };
            for rule in met(m, roles) {
                if names_company(&rule.filter) && !seen.contains(&(m.handle(), &rule.name)) {
                    seen.push((m.handle(), &rule.name));
                    findings.push(no_company(s, role, m, &rule.name));
                }
            }
            at = m
                .follow
                .as_deref()
                .and_then(|f| m.field(f))
                .and_then(|f| f.target)
                .and_then(|t| reg.get(t));
        }
    }
}

/// The read rules of `model` the run's read scope compiles, as the access compiler's `own_rules`
/// picks them: every restrict rule, and the grant rules of the roles holding read on the model
/// (the holders), unless one holder has no grant rule, which drops them all (it sees every row the
/// restrict rules allow).
fn met<'m>(model: &'m Model, roles: &RoleSet) -> Vec<&'m crate::registry::Rule> {
    let read = Operation::Read;
    let mut holders: Vec<_> = model
        .grants()
        .iter()
        .filter(|g| roles.contains(g.role) && read.granted_by(g))
        .map(|g| g.role)
        .collect();
    holders.sort_unstable();
    holders.dedup();
    let reads = model.rules().iter().filter(|r| read.in_rule(r.ops));
    let granted = holders
        .iter()
        .all(|h| reads.clone().any(|r| r.roles.contains(h)));
    reads
        .filter(|r| r.roles.is_empty() || (granted && holders.iter().any(|h| r.roles.contains(h))))
        .collect()
}

fn names_company(filter: &Filter) -> bool {
    match filter {
        Filter::And(all) | Filter::Or(all) => all.iter().any(names_company),
        Filter::Not(inner) => names_company(inner),
        Filter::Cond(c) => c.value == FilterValue::Ctx(CtxKey::Company),
    }
}

fn no_company(s: &Schedule, role: &str, model: &Model, rule_name: &str) -> Finding {
    Finding::warning(
        code::SCHEDULE_COMPANY,
        &s.origin.module,
        format!("{}/run_as", s.origin.pointer),
        format!(
            "role {role:?} reads {:?} through rule {rule_name:?}, which names $ctx company; a schedule \
             runs with no current company, so that condition fails closed instead of comparing",
            model.id
        ),
    )
    .fix(format!(
        "write the rule with $ctx companies, or run the schedule as a role whose rules on {} do not \
         name $ctx company",
        model.id
    ))
}
