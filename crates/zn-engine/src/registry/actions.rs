//! Model actions with their roles and the targets of their `ref` arguments resolved, and their
//! declared screen targets checked (decisions 4.5). A model's actions are its owner's, then those the
//! extensions of the modules that depend on it add, in module order; an action name is unique on the
//! model across modules (`ZN-E179`). Names, texts and function names are checked per manifest
//! (`check::bundle`, arguments in `check::params`), field paths against the registry (`check::logic`).

use std::collections::HashMap;

use super::build::{Builder, origin};
use super::{Action, ModelRef, Param};
use crate::check::{Finding, code};
use crate::manifest::{self, FieldKind, Manifest};

impl Builder<'_> {
    pub(super) fn actions(&mut self, m: &Manifest) {
        let module = m.module.name.as_str();
        for (i, model) in m.models.iter().enumerate() {
            let Some(owner) = self.reg.model(&model.id).map(super::Model::handle) else {
                continue;
            };
            let base = format!("/models/{i}");
            if self
                .reg
                .get(owner)
                .is_none_or(|o| o.origin.module != module || o.origin.pointer != base)
            {
                continue; // a duplicate id, already reported
            }
            let actions: Vec<Action> = model
                .actions
                .iter()
                .enumerate()
                .map(|(k, action)| self.action(module, action, &format!("{base}/actions/{k}")))
                .collect();
            if let Some(slot) = self.reg.models.get_mut(owner.0) {
                // Install order builds the owner before every module that sees its model, so its
                // actions come first, into an empty list: moved in, never copied.
                slot.actions = actions;
            }
        }
        for (e, ext) in m.extensions.iter().enumerate() {
            if ext.actions.is_empty() {
                continue;
            }
            let target_owner = ext.target.split_once(':').map_or("", |(owner, _)| owner);
            if target_owner == module || !self.visible(module, target_owner) {
                continue; // an extension of an own or an unseen model, reported with its target
            }
            let Some(target) = self.reg.model(&ext.target).map(super::Model::handle) else {
                continue; // an unknown target, reported with the extension's fields
            };
            let base = format!("/extensions/{e}/actions");
            let added: Vec<Action> = ext
                .actions
                .iter()
                .enumerate()
                .map(|(k, action)| self.action(module, action, &format!("{base}/{k}")))
                .collect();
            self.extension_actions(target, added);
        }
    }

    /// The arguments of one action; a `ref` argument's target must be a model the module sees.
    fn params(&mut self, module: &str, params: &[manifest::Param], at: &str) -> Vec<Param> {
        params
            .iter()
            .enumerate()
            .map(|(p, param)| {
                let target = match &param.kind {
                    FieldKind::Ref { target, .. } => self.resolve_model(
                        module,
                        target,
                        &format!("{at}/params/{p}/type/target"),
                        code::UNKNOWN_TARGET,
                        code::TARGET_NOT_VISIBLE,
                    ),
                    _ => None,
                };
                Param {
                    name: param.name.clone(),
                    label: param.label.clone(),
                    help: param.help.clone(),
                    kind: param.kind.clone(),
                    required: param.required,
                    pii: param.pii.unwrap_or(false),
                    default: param.default.clone(),
                    target,
                }
            })
            .collect()
    }

    /// Append the actions an extension adds to `target`, refusing a name another module already
    /// declares on it (`ZN-E179`). A name repeated inside the one extension is reported per manifest.
    /// One pass over the names already on the model, so the check stays linear in actions.
    fn extension_actions(&mut self, target: ModelRef, added: Vec<Action>) {
        let Some(slot) = self.reg.models.get_mut(target.0) else {
            return;
        };
        let taken: HashMap<&str, &str> = slot
            .actions
            .iter()
            .map(|a| (a.name.as_str(), a.origin.module.as_str()))
            .collect();
        let mut kept = Vec::with_capacity(added.len());
        for action in added {
            if let Some(by) = taken.get(action.name.as_str()) {
                self.findings.push(
                    Finding::error(
                        code::ACTION_NAME,
                        &action.origin.module,
                        format!("{}/name", action.origin.pointer),
                        format!(
                            "action {:?} is already declared on {:?} by {by:?}",
                            action.name, slot.id
                        ),
                    )
                    .fix("give the action a name of its own on this model"),
                );
                continue;
            }
            kept.push(action);
        }
        slot.actions.extend(kept);
    }

    /// One action of `module`, declared at `at`.
    fn action(&mut self, module: &str, action: &manifest::Action, at: &str) -> Action {
        let mut roles = Vec::with_capacity(action.roles.len());
        for (j, id) in action.roles.iter().enumerate() {
            let role_at = format!("{at}/roles/{j}");
            if let Some(r) = self.resolve_role(module, id, &role_at, code::ACTION_ROLE) {
                roles.push(r);
            }
        }
        let targets =
            crate::check::targets::declared(module, action.targets.as_deref(), at, self.findings);
        Action {
            name: action.name.clone(),
            label: action.label.clone(),
            help: action.help.clone(),
            function: action.function.clone(),
            ai: action.ai,
            records: action.records,
            roles,
            reads: action.reads.clone(),
            params: self.params(module, &action.params, at),
            when: action.when.clone(),
            writes: action.writes.clone(),
            sends: action.sends.clone(),
            targets,
            origin: origin(module, at),
        }
    }
}
