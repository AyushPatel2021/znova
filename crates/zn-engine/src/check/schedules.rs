//! Module schedules against the registry (docs/decisions.md "Jobs and schedules"): the run-as role
//! must read the model and every model a read path passes through, the filter must compile under that
//! role's read access (a schedule filters only on what its role may read, like any caller), and the
//! read paths follow the rules of every logic path.

use super::filters::{check_ctx, finding};
use super::logic::paths;
use super::{Finding, code};
use crate::compile::{Access, Compiler, Ctx, Date, window_refused};
use crate::filter::{CtxKey, Filter, FilterValue, Op};
use crate::registry::{Model, Operation, Registry, RoleSet, Schedule};
use zn_sql::query::Cond;

pub(super) fn check(reg: &Registry, findings: &mut Vec<Finding>) {
    let ctx = check_ctx();
    for s in reg.schedules() {
        manages_principals(reg, s, findings);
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
                // A sensitive field past what 7.11 allows is the privacy check's `ZN-E262`, once;
                // the compiler's caller refusal (`ZN-H687`) would report the same condition again.
                // The filter compiles under the role's scope, so a window answers as a caller's
                // (`ZN-F217`); a schedule's filter is declared, so it is `ZN-F219` there (#603).
                findings.extend(
                    errors
                        .into_iter()
                        .filter(|e| e.code != code::SENSITIVE)
                        .map(|e| match e.code {
                            code::WINDOW => window_refused(&e.pointer, true),
                            _ => e,
                        })
                        .map(|e| finding(e, module, &fat)),
                );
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
        "grant {role} read on {model} in the access section of its model file, or run the schedule as a role that has it"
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
/// an odd number of `not`s). A warning, as `ZN-E314` (reserved, not emitted yet) will be for a call's
/// `runAs`. The models the filter's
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
                if seen.contains(&(m.handle(), &rule.name)) {
                    continue;
                }
                seen.push((m.handle(), &rule.name));
                if names_company(&rule.filter) {
                    findings.push(no_company(s, role, m, &rule.name));
                }
                company_probes(reg, s, role, m, rule, findings);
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
        Filter::Window(_) => false,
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

// ── `$ctx companies` on a column that is no reference | status Next 24.3 ──

/// `ZN-E193` for each `in` or `not_in $ctx companies` of `rule` on a column that holds no company ids
/// by construction (not the company model's `id`, nor a reference, link or children field to it). A
/// role run tests such a column against the whole company table (decisions 2.3 "Role runs in every
/// company"): one probe per row, but inside an `or` Postgres hashes the table (41 ms at 100,000
/// companies, linear in companies; rule 18). Nothing without a principal, whose role runs fail closed.
fn company_probes(
    reg: &Registry,
    s: &Schedule,
    role: &str,
    model: &Model,
    met_rule: &crate::registry::Rule,
    findings: &mut Vec<Finding>,
) {
    let Some(company) = reg
        .principal()
        .and_then(|p| reg.get(p.model)?.field(&p.companies)?.target)
    else {
        return;
    };
    let mut paths = Vec::new();
    companies_paths(&met_rule.filter, &mut paths);
    for path in paths {
        if !holds_company_ids(reg, model, path, company) {
            let target = reg.get(company).map_or("", |c| c.id.as_str());
            findings.push(
                Finding::warning(
                    code::SCHEDULE_COMPANIES,
                    &s.origin.module,
                    format!("{}/run_as", s.origin.pointer),
                    format!(
                        "role {role:?} reads {:?} through rule {:?}, which tests {path:?} against \
                         $ctx companies; {path:?} is no reference to {target:?}, so a schedule's run \
                         probes the whole company table for it",
                        model.id, met_rule.name
                    ),
                )
                .fix(format!(
                    "make {path} a ref to {target}: its foreign key keeps every value a company, so \
                     the run tests only that it is set"
                )),
            );
        }
    }
}

/// The paths of the `in` and `not_in $ctx companies` conditions of `filter`.
fn companies_paths<'f>(filter: &'f Filter, out: &mut Vec<&'f str>) {
    match filter {
        Filter::And(all) | Filter::Or(all) => all.iter().for_each(|f| companies_paths(f, out)),
        Filter::Not(inner) => companies_paths(inner, out),
        Filter::Cond(c) => {
            if matches!(c.op, Op::In | Op::NotIn)
                && c.value == FilterValue::Ctx(CtxKey::Companies)
                && !out.contains(&c.path.as_str())
            {
                out.push(&c.path);
            }
        }
        Filter::Window(_) => {}
    }
}

/// Whether `path` from `model` ends in a column of company ids by construction: the company model's
/// own `id`, or a field whose target is the company model. Any other system column (`created_by`,
/// `version`) is not, as the compiler gives it no `ids_of`; an unresolved path is reported elsewhere.
fn holds_company_ids(
    reg: &Registry,
    model: &Model,
    path: &str,
    company: crate::registry::ModelRef,
) -> bool {
    let mut at = model;
    let mut parts = path.split('.').peekable();
    while let Some(part) = parts.next() {
        let last = parts.peek().is_none();
        if last && part == "id" {
            return at.handle() == company;
        }
        let Some(field) = at.field(part) else {
            return !(last && crate::physical::SYSTEM_COLUMNS.contains(&part));
        };
        if last {
            return field.target == Some(company);
        }
        let Some(next) = field.target.and_then(|t| reg.get(t)) else {
            return true;
        };
        at = next;
    }
    true
}

// ── A role run never manages users or roles (decisions 2.3 "As built") ──

/// A schedule runs unattended, so its role, with every role it implies, may not create, update or delete
/// the principal's user or role records: role assignment is an administrator's act (7.9), and a run role
/// that could write it would make whoever controls the module's logic an administrator in every tenant.
/// Reading them stays allowed. Also the path through `implies` of another module's role, which the
/// registry's own-module rule (`ZN-E190`) cannot see.
fn manages_principals(reg: &Registry, s: &Schedule, findings: &mut Vec<Finding>) {
    let Some(principal) = reg.principal() else {
        return;
    };
    let role = reg.role_at(s.run_as).map_or("", |r| r.id.as_str());
    let roles = reg.role_set([role]);
    // As the run compiles it: no user, so a rule on `$ctx user` (a user's own record) meets nothing.
    let ctx = Ctx::role_run(0, Date::UNIX_EPOCH);
    for target in [principal.model, principal.role_model] {
        let Some(model) = reg.get(target) else {
            continue;
        };
        let writes = [Operation::Create, Operation::Update, Operation::Delete]
            .into_iter()
            .any(|op| {
                let mut compiler = Compiler::new(reg, &ctx);
                match compiler.scope(model.handle(), &roles, op, None) {
                    Ok(Access::Deny) => false,
                    Ok(Access::Allow(scope)) => scope.rows != Cond::False,
                    // A rule that does not compile is reported where it is declared; refuse here too.
                    Err(_) => true,
                }
            });
        if writes {
            findings.push(
                Finding::error(
                    code::SCHEDULE_ROLE,
                    s.origin.module.as_str(),
                    format!("{}/run_as", s.origin.pointer),
                    format!(
                        "role {role:?}, with the roles it implies, may change {:?}; a schedule never manages users or roles",
                        model.id
                    ),
                )
                .fix(format!(
                    "run the schedule as a role that may at most read {}, and leave user and role changes to an administrator",
                    model.id
                )),
            );
            return;
        }
    }
}
