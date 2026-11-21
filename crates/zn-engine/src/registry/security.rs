//! Roles, role implication, access entries and record rules, indexed per model.

use std::collections::BTreeSet;

use super::build::{Builder, origin};
use super::{Grant, Role, RoleRef, Rule};
use crate::check::names::list;
use crate::check::{Finding, code};
use crate::manifest::Manifest;

impl Builder<'_> {
    fn visible_roles(&self, from: &str) -> String {
        list(
            self.reg
                .roles
                .iter()
                .filter(|r| self.visible(from, &r.origin.module))
                .map(|r| r.id.as_str()),
        )
    }

    /// Resolve a model id seen from module `from`, or report why not (`None` when already reported).
    pub(super) fn resolve_role(
        &mut self,
        from: &str,
        id: &str,
        at: &str,
        what: &'static str,
    ) -> Option<RoleRef> {
        match self.reg.role(id) {
            Some(r)
                if self
                    .reg
                    .role_at(r)
                    .is_some_and(|role| self.visible(from, &role.origin.module)) =>
            {
                Some(r)
            }
            found => {
                let why = if found.is_some() {
                    format!("role {id:?} belongs to a module that is not in depends")
                } else {
                    format!("unknown role {id:?}")
                };
                let fix = format!("use one of: {}", self.visible_roles(from));
                self.findings
                    .push(Finding::error(what, from, at, why).fix(fix));
                None
            }
        }
    }

    pub(super) fn roles(&mut self, m: &Manifest) {
        let module = m.module.name.as_str();
        for (i, role) in m.roles.iter().enumerate() {
            let at = format!("/roles/{i}");
            if self.reg.role_index.contains_key(&role.id) {
                self.findings.push(
                    Finding::error(
                        code::DUPLICATE_ROLE,
                        module,
                        format!("{at}/id"),
                        format!("role {:?} is declared more than once", role.id),
                    )
                    .fix("give each role its own id"),
                );
                continue;
            }
            let r = RoleRef(self.reg.roles.len());
            self.reg.role_index.insert(role.id.clone(), r);
            self.reg.roles.push(Role {
                id: role.id.clone(),
                label: role.label.clone(),
                help: role.help.clone(),
                implies: Vec::new(),
                origin: origin(module, &at),
            });
        }
    }

    pub(super) fn implies(&mut self, m: &Manifest) {
        let module = m.module.name.as_str();
        for (i, role) in m.roles.iter().enumerate() {
            let at = format!("/roles/{i}");
            let Some(me) = self.reg.role(&role.id) else {
                continue;
            };
            if self
                .reg
                .role_at(me)
                .is_some_and(|r| r.origin.pointer != at || r.origin.module != module)
            {
                continue; // a duplicate, already reported
            }
            let mut implied = Vec::new();
            for (j, id) in role.implies.iter().enumerate() {
                let at = format!("{at}/implies/{j}");
                if let Some(r) = self.resolve_role(module, id, &at, code::ROLE_IMPLIES) {
                    implied.push(r);
                }
            }
            if let Some(slot) = self.reg.roles.get_mut(me.0) {
                slot.implies = implied;
            }
        }
    }

    /// A role implying itself through others would make the implied set ill-defined: report each cycle
    /// once, at its role with the smallest id.
    pub(super) fn role_cycles(&mut self) {
        let mut cycles: BTreeSet<Vec<usize>> = BTreeSet::new();
        for start in 0..self.reg.roles.len() {
            let mut path = vec![start];
            self.role_walk(start, &mut path, &mut cycles);
        }
        for cycle in cycles {
            let (Some(&first), Some(&second)) = (cycle.first(), cycle.get(1).or(cycle.first()))
            else {
                continue;
            };
            let Some(role) = self.reg.roles.get(first) else {
                continue;
            };
            let j = role.implies.iter().position(|r| r.0 == second).unwrap_or(0);
            let names: Vec<&str> = cycle
                .iter()
                .chain(cycle.first())
                .filter_map(|&i| self.reg.roles.get(i).map(|r| r.id.as_str()))
                .collect();
            let finding = Finding::error(
                code::ROLE_CYCLE,
                &role.origin.module,
                format!("{}/implies/{j}", role.origin.pointer),
                format!("roles imply each other in a cycle: {}", names.join(" -> ")),
            )
            .fix("remove one implies entry so implication flows one way");
            self.findings.push(finding);
        }
    }

    fn role_walk(&self, at: usize, path: &mut Vec<usize>, cycles: &mut BTreeSet<Vec<usize>>) {
        let Some(role) = self.reg.roles.get(at) else {
            return;
        };
        for next in role.implies.iter().map(|r| r.0) {
            if let Some(pos) = path.iter().position(|p| *p == next) {
                let mut cycle = path[pos..].to_vec();
                if let Some(min) = cycle
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, r)| **r)
                    .map(|(i, _)| i)
                {
                    cycle.rotate_left(min);
                }
                cycles.insert(cycle);
            } else if path.first().is_some_and(|s| *s < next) {
                path.push(next);
                self.role_walk(next, path, cycles);
                path.pop();
            }
        }
    }

    pub(super) fn security(&mut self, m: &Manifest) {
        let module = m.module.name.as_str();
        for (k, entry) in m.access.iter().enumerate() {
            let at = format!("/access/{k}");
            let model = self.resolve_model(
                module,
                &entry.model,
                &format!("{at}/model"),
                code::ACCESS_MODEL,
                code::ACCESS_MODEL,
            );
            let role = self.resolve_role(
                module,
                &entry.role,
                &format!("{at}/role"),
                code::ACCESS_ROLE,
            );
            if let Some(r) = role
                && let Some(owner) = self.reg.role_at(r).map(|x| x.origin.module.clone())
                && owner != module
            {
                self.findings.push(
                    Finding::warning(
                        code::FOREIGN_ROLE_ACCESS,
                        module,
                        format!("{at}/role"),
                        format!("{module:?} grants rights to {:?}, a role of {owner:?}", entry.role),
                    )
                    .fix("grant rights to a role of this module (it may imply the other role), or keep this on purpose"),
                );
            }
            if let (Some(model), Some(role)) = (model, role)
                && let Some(slot) = self.reg.models.get_mut(model.0)
            {
                slot.grants.push(Grant {
                    role,
                    read: entry.read,
                    create: entry.create,
                    update: entry.update,
                    delete: entry.delete,
                    origin: origin(module, &at),
                });
            }
        }
        for (k, rule) in m.rules.iter().enumerate() {
            let at = format!("/rules/{k}");
            let model = self.resolve_model(
                module,
                &rule.model,
                &format!("{at}/model"),
                code::RULE_MODEL,
                code::RULE_MODEL,
            );
            let mut roles = Vec::new();
            let mut ok = true;
            for (j, id) in rule.roles.iter().enumerate() {
                match self.resolve_role(module, id, &format!("{at}/roles/{j}"), code::RULE_ROLE) {
                    Some(r) => roles.push(r),
                    None => ok = false,
                }
            }
            if let Some(model) = model
                && let Some(slot) = self.reg.models.get(model.0)
                && let Some(first) = slot.rules.iter().find(|r| r.name == rule.name)
            {
                let finding = Finding::error(
                    code::DUPLICATE_RULE,
                    module,
                    format!("{at}/name"),
                    format!(
                        "{:?} already has a rule {:?} (declared by {:?})",
                        rule.model, rule.name, first.origin.module
                    ),
                )
                .fix("give the rule a name not used by another rule of this model");
                self.findings.push(finding);
                continue;
            }
            if let (Some(model), true) = (model, ok)
                && let Some(slot) = self.reg.models.get_mut(model.0)
            {
                slot.rules.push(Rule {
                    name: rule.name.clone(),
                    roles,
                    filter: rule.filter.clone(),
                    ops: rule.ops,
                    origin: origin(module, &at),
                });
            }
        }
    }
}
