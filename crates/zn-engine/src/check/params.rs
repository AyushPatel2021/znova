//! Per-action checks of the arguments an action declares (`params`, docs/decisions.md section 2.2).
//! An argument is a value of a field kind, so it is checked like a field (name, texts, `pii`, kind
//! options, default); on top of that it may not be a file or a many-valued relation, names are unique
//! on the action, and a `money` argument's currency is a `ref` argument of the same action. A `ref`
//! argument's target is resolved by the registry. An action declares at most [`MAX_ACTION_PARAMS`]
//! arguments.

use std::collections::HashSet;

use super::code;
use super::local::Local;
use super::names::list;
use crate::manifest::{Action, Field, FieldKind, MAX_ACTION_PARAMS, OnDelete, Param, Unbuilt};

impl Local<'_> {
    pub(super) fn params(&mut self, action: &Action, at: &str) {
        if action.params.len() > MAX_ACTION_PARAMS {
            self.error(
                code::ACTION_PARAMS,
                format!("{at}/params"),
                format!(
                    "action {:?} declares {} arguments, over the {MAX_ACTION_PARAMS} one action may take",
                    action.name,
                    action.params.len()
                ),
                "take fewer arguments, or split the action",
            );
        }
        let mut names = HashSet::new();
        for (p, param) in action.params.iter().enumerate() {
            let pat = format!("{at}/params/{p}");
            self.field(&as_field(param), &pat);
            if let Some(kind) = refused(&param.kind) {
                self.error(
                    code::ACTION_PARAM,
                    format!("{pat}/type"),
                    format!(
                        "argument {:?} of action {:?} is a {kind}, which an action cannot take",
                        param.name, action.name
                    ),
                    "take a ref argument per record, or attach files to the record before the action",
                );
            }
            if let FieldKind::Ref { on_delete, .. } = &param.kind
                && *on_delete != OnDelete::Restrict
            {
                self.error(
                    code::ACTION_PARAM,
                    format!("{pat}/type/on_delete"),
                    format!(
                        "argument {:?} of action {:?} sets on_delete, but an argument is never stored",
                        param.name, action.name
                    ),
                    "remove on_delete from the argument",
                );
            }
            if !names.insert(param.name.as_str()) {
                self.error(
                    code::ACTION_PARAM,
                    format!("{pat}/name"),
                    format!(
                        "argument {:?} is declared twice on action {:?}",
                        param.name, action.name
                    ),
                    "give each argument its own name",
                );
            }
            if let FieldKind::Money { currency } = &param.kind {
                let is_ref =
                    |q: &&Param| q.name == *currency && matches!(q.kind, FieldKind::Ref { .. });
                if !action.params.iter().any(|q| is_ref(&q)) {
                    let refs = list(
                        action
                            .params
                            .iter()
                            .filter(|q| matches!(q.kind, FieldKind::Ref { .. }))
                            .map(|q| q.name.as_str()),
                    );
                    self.error(
                        code::MONEY_CURRENCY,
                        format!("{pat}/type/currency"),
                        format!(
                            "{currency:?} is not a reference argument of action {:?}",
                            action.name
                        ),
                        format!("name a ref argument to the currency model of this action: {refs}"),
                    );
                }
            }
        }
    }
}

/// The argument as the field it is checked like: never stored, so no stable id, flags, logic or
/// `on_delete` (refused on its own above).
fn as_field(param: &Param) -> Field {
    let kind = match &param.kind {
        FieldKind::Ref { target, .. } => FieldKind::Ref {
            target: target.clone(),
            on_delete: OnDelete::Restrict,
        },
        other => other.clone(),
    };
    Field {
        name: param.name.clone(),
        stable_id: 0,
        label: param.label.clone(),
        help: param.help.clone(),
        kind,
        required: param.required,
        readonly: false,
        index: false,
        pii: param.pii,
        secret: false,
        sensitive: false,
        lookup: false,
        erase: None,
        ai: false,
        untrusted: false,
        subject: None,
        default: param.default.clone(),
        compute: None,
        default_function: None,
        sequence: None,
        // A key not built yet is refused on the argument itself (`ZN-E625`).
        fits: Unbuilt::default(),
        default_reads: Unbuilt::default(),
        duplicate: Unbuilt::default(),
        default_settings: Unbuilt::default(),
        by: Unbuilt::default(),
    }
}

/// The kinds an argument cannot have, by name.
fn refused(kind: &FieldKind) -> Option<&'static str> {
    match kind {
        FieldKind::File { .. } => Some("file"),
        FieldKind::RefMany { .. } => Some("ref_many"),
        FieldKind::Children { .. } => Some("children"),
        _ => None,
    }
}
