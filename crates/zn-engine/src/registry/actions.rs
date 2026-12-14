//! Model actions with their roles and the targets of their `ref` arguments resolved. Names, texts and
//! function names are checked per manifest (`check::bundle`, arguments in `check::params`), field paths
//! against the registry (`check::logic`).

use super::build::{Builder, origin};
use super::{Action, Param};
use crate::check::code;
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
            let mut actions = Vec::with_capacity(model.actions.len());
            for (k, action) in model.actions.iter().enumerate() {
                let at = format!("{base}/actions/{k}");
                let mut roles = Vec::with_capacity(action.roles.len());
                for (j, id) in action.roles.iter().enumerate() {
                    let role_at = format!("{at}/roles/{j}");
                    if let Some(r) = self.resolve_role(module, id, &role_at, code::ACTION_ROLE) {
                        roles.push(r);
                    }
                }
                actions.push(Action {
                    name: action.name.clone(),
                    label: action.label.clone(),
                    help: action.help.clone(),
                    function: action.function.clone(),
                    ai: action.ai,
                    records: action.records,
                    roles,
                    reads: action.reads.clone(),
                    params: self.params(module, &action.params, &at),
                    when: action.when.clone(),
                    writes: action.writes.clone(),
                    sends: action.sends.clone(),
                    origin: origin(module, &at),
                });
            }
            if let Some(slot) = self.reg.models.get_mut(owner.0) {
                slot.actions = actions;
            }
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
}
