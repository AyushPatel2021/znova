//! Named logic checks switched off by another module (`extend(..., { checks: { name: false } })`,
//! docs/decisions.md section 4 "Module authoring"): the extension's `disable` names logic constraints of
//! its target, which leave the target's constraints, so nothing runs them while the module is installed.
//! Only logic constraints: a unique or check constraint is a database object, which the planner changes
//! with its risk level (section 5), never a module from the side.

use super::build::Builder;
use crate::check::{Finding, code};
use crate::manifest::{Constraint, Manifest};

impl Builder<'_> {
    pub(super) fn disable(&mut self, m: &Manifest) {
        let module = m.module.name.as_str();
        for (e, ext) in m.extensions.iter().enumerate() {
            if ext.disable.is_empty() {
                continue;
            }
            let base = format!("/extensions/{e}/disable");
            if !ext.disable.windows(2).all(|w| w[0] < w[1]) {
                self.findings.push(
                    Finding::error(
                        code::DISABLE,
                        module,
                        base.clone(),
                        "disable is not sorted or repeats a name",
                    )
                    .fix("rebuild the module: the build writes the list sorted"),
                );
            }
            let Some(target) = self.reg.model(&ext.target).map(super::Model::handle) else {
                continue; // an unknown or invisible target is reported with the extension's fields
            };
            if !self.visible(
                module,
                ext.target.split_once(':').map_or("", |(owner, _)| owner),
            ) {
                continue;
            }
            for (k, name) in ext.disable.iter().enumerate() {
                let at = format!("{base}/{k}");
                let Some(model) = self.reg.models.get_mut(target.0) else {
                    continue;
                };
                let found = model
                    .constraints
                    .iter()
                    .position(|c| constraint_name(c) == name);
                match found.and_then(|i| model.constraints.get(i).map(|c| (i, c))) {
                    Some((i, Constraint::Logic { .. })) => {
                        model.constraints.remove(i);
                    }
                    Some((_, _)) => self.findings.push(
                        Finding::error(code::DISABLE, module, at, format!("{name:?} of {:?} is a database constraint, not a logic check", ext.target))
                            .fix("only logic checks can be switched off by another module; a unique or check constraint changes through the owner's release"),
                    ),
                    None => {
                        let logic: Vec<&str> = model
                            .constraints
                            .iter()
                            .filter(|c| matches!(c, Constraint::Logic { .. }))
                            .map(constraint_name)
                            .collect();
                        self.findings.push(
                            Finding::error(code::DISABLE, module, at, format!("{:?} has no logic check {name:?}", ext.target)).fix(if logic.is_empty() {
                                "the model has no logic checks to switch off".to_owned()
                            } else {
                                format!("use one of: {}", logic.join(", "))
                            }),
                        );
                    }
                }
            }
        }
    }
}

fn constraint_name(c: &Constraint) -> &str {
    match c {
        Constraint::Unique { name, .. }
        | Constraint::Check { name, .. }
        | Constraint::Logic { name, .. } => name,
    }
}
