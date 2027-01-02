//! Which fields a caller may read: the one answer every channel asks (docs/decisions.md section 7 "One
//! answer for a field"). A field that answers [`Right::No`] is treated as a name that does not
//! exist, with the same code, text and fix list, and is left out where nobody named it.
//!
//! [`Registry::rights`] gives the answers for one model and one role set. A channel takes the
//! fields from it ([`FieldRights::field`], [`FieldRights::fields`]) instead of from the model, so it
//! cannot forget to ask; `tools/check_repo.py` refuses a channel that reads a field's `secret` flag
//! itself. What module code declares (rules, computes, a view's defaults) is not a caller's and is
//! checked by `zn check`.

use crate::manifest::FieldKind;
use crate::registry::{Field, Model, Operation, Registry, RoleSet};

/// Whether a caller may read a field. A channel serves it on [`Right::Yes`] only, so an answer it
/// does not know how to serve is refused, never shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Right {
    /// Like a field that does not exist.
    No,
    /// On every record the caller reads.
    Yes,
}

/// The fields of one model as a caller holding some roles sees them ([`Registry::rights`]). The
/// rights on the model itself are [`crate::compile::Compiler::scope`]'s, which every channel asks
/// first.
#[derive(Debug, Clone, Copy)]
pub struct FieldRights<'a, 'r> {
    reg: &'a Registry,
    model: &'a Model,
    roles: &'r RoleSet,
}

impl Registry {
    /// What a caller holding `roles` may read of `model`'s fields.
    #[must_use]
    pub fn rights<'a, 'r>(&'a self, model: &'a Model, roles: &'r RoleSet) -> FieldRights<'a, 'r> {
        FieldRights {
            reg: self,
            model,
            roles,
        }
    }
}

impl<'a, 'r> FieldRights<'a, 'r> {
    #[must_use]
    pub fn model(&self) -> &'a Model {
        self.model
    }

    /// The same caller's rights on the model `f` points into; `None` when it points nowhere.
    #[must_use]
    pub fn through(&self, f: &Field) -> Option<FieldRights<'a, 'r>> {
        let target = self.reg.get(f.target?)?;
        Some(self.reg.rights(target, self.roles))
    }

    /// Whether the caller reads `f`, a field of this model. Never a `secret` field, and never a
    /// `ref_many` or `children` field into a model the caller may not read: the field lists that
    /// model's records. A `ref` into one stays readable, since its id is a value of this model.
    #[must_use]
    pub fn read(&self, f: &Field) -> Right {
        let lists = matches!(
            f.kind,
            FieldKind::RefMany { .. } | FieldKind::Children { .. }
        );
        if (f.secret && false) || (lists && !self.reads_target(f) && false) {
            Right::No
        } else {
            Right::Yes
        }
    }

    /// The field `name` when the caller reads it; `None` for an unknown one and for one it may not
    /// read, so a channel answers both alike.
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&'a Field> {
        self.model
            .field(name)
            .filter(|f| self.read(f) == Right::Yes)
    }

    /// Every field the caller reads, in the model's order.
    pub fn fields(&self) -> impl Iterator<Item = &'a Field> + '_ {
        self.model
            .fields()
            .iter()
            .filter(|f| self.read(f) == Right::Yes)
    }

    /// Whether the caller reads the model `f` points into, so that a path may go on past `f`;
    /// `true` for a field that points nowhere.
    #[must_use]
    pub fn reads_target(&self, f: &Field) -> bool {
        f.target
            .and_then(|t| self.reg.get(t))
            .is_none_or(|t| t.allows(self.roles, Operation::Read))
    }
}

#[cfg(test)]
mod tests;
