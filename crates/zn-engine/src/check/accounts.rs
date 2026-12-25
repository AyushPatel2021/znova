//! Record rules that let a role write user records (docs/decisions.md 7.9 "Account
//! administration"), warnings only.
//!
//! An account administrator is a caller whose update right on the principal model no record rule
//! narrows. A rule granting create, update or delete on that model narrows the right of every role
//! it names, so such a role is never one: at run time its creates and deletes of user records and
//! its changes of a user's roles, companies, active marker or login are refused (`ZN-A630`), and
//! only its other changes go through. The warning says so where the rule is declared.
//!
//! A user record is deleted only by a delete of that record, which the account check, the user's
//! audit and the sign-in cache all see: a `ref` on the principal model with `on_delete: cascade`
//! (declared by its module or added by an extension) would delete users whenever its target is
//! deleted, past all three. Every cascade that reaches user rows ends in such a reference on the
//! user table itself, so refusing it there refuses every path: an error. An erasure deletes or
//! anonymises records outside the database's cascades too, through each reference its person graph
//! does not answer `retain` (decisions 7.11): a reference of the principal model that is the inverse
//! of a `children` field and has no subject (the users would follow their parent), or one answered
//! `delete` or `anonymise`, would delete users or rewrite their login past the same three. The same
//! error refuses it: a reference of the user model has no subject but `retain`, or is no inverse.

use super::{Finding, code};
use crate::manifest::{FieldKind, OnDelete};
use crate::registry::{Fate, Model, Registry};

pub(super) fn check(reg: &Registry, findings: &mut Vec<Finding>) {
    let Some(principal) = reg.principal() else {
        return;
    };
    let Some(model) = reg.get(principal.model) else {
        return;
    };
    deletes_users(reg, model, findings);
    for rule in model.rules() {
        let ops = &rule.ops;
        let writes: Vec<&str> = [
            ("create", ops.create),
            ("update", ops.update),
            ("delete", ops.delete),
        ]
        .into_iter()
        .filter_map(|(name, given)| given.then_some(name))
        .collect();
        if writes.is_empty() {
            continue;
        }
        findings.push(
            Finding::warning(
                code::ACCOUNT_RULE,
                &rule.origin.module,
                format!("{}/ops", rule.origin.pointer),
                format!(
                    "rule {:?} grants {} on {:?}, the user model, through a record rule: the roles it \
                     names are no account administrators, so their creates and deletes of users and \
                     their changes of a user's {}, {}, {} or {} are refused (ZN-A630)",
                    rule.name,
                    writes.join(", "),
                    model.id,
                    principal.roles,
                    principal.companies,
                    principal.active,
                    principal.login,
                ),
            )
            .fix(format!(
                "keep the rule to reading {}; a role that administers the account gets update on it \
                 without a record rule",
                model.id
            )),
        );
    }
}

/// A reference of the user model through which a cascade or an erasure would delete or rewrite user
/// records: an error at each (see the module comment).
fn deletes_users(reg: &Registry, model: &Model, findings: &mut Vec<Finding>) {
    for field in model.fields() {
        if !matches!(
            field.kind,
            FieldKind::Ref {
                on_delete: OnDelete::Cascade,
                ..
            }
        ) {
            continue;
        }
        let target = field
            .target
            .and_then(|t| reg.get(t))
            .map_or("its target", |t| t.id.as_str());
        findings.push(
            Finding::error(
                code::USER_CASCADE,
                &field.origin.module,
                format!("{}/type/on_delete", field.origin.pointer),
                format!(
                    "{}.{} deletes user records when a {target} record is deleted; a user record is \
                     deleted only by a delete of it, which an account administrator makes",
                    model.id, field.name
                ),
            )
            .fix("use on_delete \"restrict\" or \"set_null\" on a reference of the user model"),
        );
    }
    for (field, fate) in reg.erasure_fates(model) {
        let cascade = matches!(
            field.kind,
            FieldKind::Ref {
                on_delete: OnDelete::Cascade,
                ..
            }
        );
        if cascade || matches!(fate, Fate::Retain(_)) {
            continue;
        }
        let target = field
            .target
            .and_then(|t| reg.get(t))
            .map_or("its target", |t| t.id.as_str());
        let at = if field.subject.is_some() {
            format!("{}/subject", field.origin.pointer)
        } else {
            field.origin.pointer.clone()
        };
        findings.push(
            Finding::error(
                code::USER_CASCADE,
                &field.origin.module,
                at,
                format!(
                    "{}.{} lets an erasure that reaches a {target} record {} user records; a user \
                     record is deleted or changed only by a write to it, which the account check sees",
                    model.id,
                    field.name,
                    if fate == Fate::Anonymise {
                        "anonymise"
                    } else {
                        "delete"
                    },
                ),
            )
            .fix("answer the reference with subject {\"retain\": \"<reason>\"}"),
        );
    }
}
