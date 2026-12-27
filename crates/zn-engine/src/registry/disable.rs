//! Named checks switched off by another module (`extend(..., { checks: { name: false } })`,
//! docs/decisions.md section 4 "Module authoring", 2.2 "Caller checks"): the extension's `disable` names
//! logic checks or caller checks of its target, which leave the target's constraints, so nothing runs
//! them while the module is installed. Only those two kinds, which the write path runs: a unique or a
//! `where` check is a database object, which the planner changes with its risk level (section 5), never
//! a module from the side.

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
                let found = model.constraints.iter().position(|c| c.name() == name);
                match found.and_then(|i| model.constraints.get(i).map(|c| (i, c))) {
                    Some((i, Constraint::Logic { .. } | Constraint::Caller { .. })) => {
                        model.constraints.remove(i);
                    }
                    Some((_, _)) => self.findings.push(
                        Finding::error(code::DISABLE, module, at, format!("{name:?} of {:?} is a database constraint, not a logic or caller check", ext.target))
                            .fix("only logic and caller checks can be switched off by another module; a unique or check constraint changes through the owner's release"),
                    ),
                    None => {
                        let named: Vec<&str> = model
                            .constraints
                            .iter()
                            .filter(|c| switchable(c))
                            .map(Constraint::name)
                            .collect();
                        self.findings.push(
                            Finding::error(code::DISABLE, module, at, format!("{:?} has no logic or caller check {name:?}", ext.target)).fix(if named.is_empty() {
                                "the model has no logic or caller checks to switch off".to_owned()
                            } else {
                                format!("use one of: {}", named.join(", "))
                            }),
                        );
                    }
                }
            }
        }
    }
}

/// Whether another module may switch `c` off: a check the write path runs, never a database object.
const fn switchable(c: &Constraint) -> bool {
    matches!(c, Constraint::Logic { .. } | Constraint::Caller { .. })
}
