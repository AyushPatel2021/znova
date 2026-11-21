//! `ref` values a caller cannot read: conditions on them compare as empty, and sorting or grouping on
//! them needs every target readable (`docs/decisions.md` section 7).

use zn_sql::Ident;
use zn_sql::query::{Col, Cond};

use super::filter::{Walk, col, exists};
use super::{Compiler, Reader, Scope, and, or};
use crate::filter::{Condition, FilterValue, Op};
use crate::manifest::FieldKind;
use crate::registry::{Field, Model, Operation, RoleSet};

/// Whether a row whose value is empty matches the condition: `= null`, and the two-valued `!=` and
/// `not_in`, which keep empty values.
fn null_matches(c: &Condition) -> bool {
    match (c.op, &c.value) {
        (Op::Eq, FilterValue::Null) | (Op::NotIn, _) => true,
        (Op::Ne, v) => *v != FilterValue::Null,
        _ => false,
    }
}

impl<'a> Compiler<'a> {
    /// Whether `roles` may read every record the `ref` field `f` can point at: its target is
    /// readable and has no read rule for them. Sorting or grouping on a `ref` needs it, so the order
    /// of hidden ids never shows.
    pub(crate) fn sees_every_target(&mut self, f: &Field, column: &Ident, roles: &RoleSet) -> bool {
        // Only the answer matters here, and it fails closed: a record rule that does not compile
        // (never after a clean `zn check`) makes it `false` without failing the caller's statement.
        let before = self.errors.len();
        let all = match (
            f.target.and_then(|t| self.reg.get(t)),
            self.ident(super::ROOT_ALIAS),
        ) {
            (Some(target), Some(alias)) => {
                let probe = Col {
                    alias,
                    column: column.clone(),
                };
                self.visible_target(target, probe, roles) == Cond::True
                    && self.errors.len() == before
            }
            _ => false,
        };
        self.errors.truncate(before);
        all
    }

    /// Whether the caller of `scope` may group or sort on the `ref` field `field` of its model:
    /// every record it can point at is readable to the caller (see [`Compiler::order`]). `false` for
    /// any other field, or a field of another model. Never adds a compile error.
    pub fn sees_every_target_of(&mut self, scope: &Scope, field: &Field) -> bool {
        let of_scope = self
            .reg
            .get(scope.model)
            .is_some_and(|m| m.fields().iter().any(|f| std::ptr::eq(f, field)));
        let Some(column) = field.column().filter(|_| of_scope) else {
            return false;
        };
        matches!(field.kind, FieldKind::Ref { .. })
            && self.sees_every_target(field, column, &scope.roles)
    }

    /// The rows where the `ref` at `column` names a target the caller may read, or `True` when every
    /// target is readable (a set reference always points at an existing row, by its foreign key), or
    /// `False` when none is.
    pub(crate) fn visible_target(
        &mut self,
        target: &'a Model,
        column: Col,
        roles: &RoleSet,
    ) -> Cond {
        if !target.allows(roles, Operation::Read) {
            return Cond::False;
        }
        let (Some(a), Some(id)) = (self.next_alias(), self.ident("id")) else {
            return Cond::False;
        };
        match self.rules_at(target, &a, roles, Operation::Read) {
            Cond::True => Cond::True,
            readable => exists(&target.table, &a, vec![(col(&a, id), column)], readable),
        }
    }

    /// A caller's condition on a `ref` value, compiled as if a target the caller cannot read were
    /// empty, so neither comparisons nor `= null` disclose hidden ids. Declared filters are trusted.
    pub(crate) fn ref_leaf(
        &mut self,
        target: Option<&'a Model>,
        column: Col,
        leaf: Cond,
        w: Walk<'_>,
    ) -> Cond {
        let (Reader::Roles(roles), Some(target)) = (w.reader, target) else {
            return leaf;
        };
        // Constant leaves (`in []`, `not_in []`) need no guard either way.
        if (leaf == Cond::False && !null_matches(w.c)) || (leaf == Cond::True && null_matches(w.c))
        {
            return leaf;
        }
        match self.visible_target(target, column, roles) {
            Cond::True => leaf,
            visible if null_matches(w.c) => {
                let hidden = if visible == Cond::False {
                    Cond::True
                } else {
                    Cond::Not(Box::new(visible))
                };
                or(vec![leaf, hidden])
            }
            visible => and(vec![visible, leaf]),
        }
    }
}
