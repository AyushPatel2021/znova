//! Access: the one path every caller goes through.
//!
//! rows = AND(restrict rules) AND OR over each caller role R holding the model right for the operation,
//! where R contributes the OR of its own grant rules, or TRUE when it has none. Adding a role can only
//! add rows, never remove them. No role with the model right means [`Access::Deny`].
//!
//! A model that follows a parent (`follow`, docs/decisions.md section 4 "Module authoring") also needs
//! its parent row to pass the parent's rules: `EXISTS (parent WHERE parent.id = row.<follow> AND
//! rules(parent))`, for `read` the parent's read rules, for `create`, `update` and `delete` its update
//! rules (changing a line changes its order). The parent's rules count only for roles holding the
//! parent's model right for that operation, so a role without it gets no rows (fail closed). A row whose
//! `follow` field is empty has no parent and is never reachable through it.

use zn_sql::Ident;
use zn_sql::query::Cond;

use super::filter::{col, exists};
use super::{Access, CompileError, Compiler, MAX_FOLLOW, Reader, Scope, and, limits, or};
use crate::filter::Filter;
use crate::registry::{Model, ModelRef, Operation, RoleRef, RoleSet};

impl<'a> Compiler<'a> {
    /// The rows of `model` (aliased [`super::ROOT_ALIAS`]) that `roles` may `op`, without a caller
    /// filter. Same as [`Compiler::scope`] with `None`.
    ///
    /// # Errors
    /// A record rule that does not compile (never after a clean `zn check`).
    pub fn access(
        &mut self,
        model: ModelRef,
        roles: &RoleSet,
        op: Operation,
    ) -> Result<Access, Vec<CompileError>> {
        self.scope(model, roles, op, None)
    }

    /// The single entry for callers on every channel: access for `op` combined with the caller's own
    /// `filter`, which may name only fields the caller can read and is capped in size. For `Create`
    /// the rows condition must hold for the new rows.
    ///
    /// # Errors
    /// Every problem in `filter`, or a record rule that does not compile.
    pub fn scope(
        &mut self,
        model: ModelRef,
        roles: &RoleSet,
        op: Operation,
        filter: Option<&Filter>,
    ) -> Result<Access, Vec<CompileError>> {
        if let Some(f) = filter {
            let too_big = limits::check(f, &self.ctx.filter_limits);
            if !too_big.is_empty() {
                return Err(too_big);
            }
        }
        let (Some(m), Some(root)) = (self.model(model), self.ident(super::ROOT_ALIAS)) else {
            return self.finish(Access::Deny);
        };
        if !m.allows(roles, op) {
            return self.finish(Access::Deny);
        }
        let rows = self.rules_at(m, &root, roles, op);
        let own = match filter {
            Some(f) => self.root_filter(model, f, Reader::Roles(roles), false),
            None => Cond::True,
        };
        let scope = Scope {
            rows: and(vec![rows, own]),
            model,
            roles: roles.clone(),
        };
        self.finish(Access::Allow(scope))
    }

    /// [`Compiler::scope`] for a filter received as JSON (API, MCP, chat, AI queries).
    ///
    /// # Errors
    /// `ZN-F200` when the JSON is not a filter, else as [`Compiler::scope`].
    pub fn scope_json(
        &mut self,
        model: ModelRef,
        roles: &RoleSet,
        op: Operation,
        filter: Option<&serde_json::Value>,
    ) -> Result<Access, Vec<CompileError>> {
        let parsed = filter.map(limits::parse).transpose()?;
        self.scope(model, roles, op, parsed.as_ref())
    }

    /// The record-rule condition for `roles` and `op` on `model` at `alias` (see the module docs).
    pub(crate) fn rules_at(
        &mut self,
        model: &'a Model,
        alias: &Ident,
        roles: &RoleSet,
        op: Operation,
    ) -> Cond {
        let own = self.own_rules(model, alias, roles, op);
        match self.follow(model, alias, roles, op) {
            Some(parent) => and(vec![own, parent]),
            None => own,
        }
    }

    /// The parent's rules a `follow` model's rows need; `None` when the model follows nothing.
    fn follow(
        &mut self,
        model: &'a Model,
        alias: &Ident,
        roles: &RoleSet,
        op: Operation,
    ) -> Option<Cond> {
        let name = model.follow.as_ref()?;
        let field = model.field(name);
        let column = field.and_then(|f| f.column()).cloned();
        let parent = field.and_then(|f| f.target).and_then(|t| self.model(t));
        let (Some(column), Some(parent)) = (column, parent) else {
            return Some(Cond::False); // reported by zn check (ZN-E231)
        };
        if self.follow_depth >= MAX_FOLLOW {
            return Some(Cond::False);
        }
        let (Some(a), Some(id)) = (self.next_alias(), self.ident("id")) else {
            return Some(Cond::False);
        };
        let parent_op = if matches!(op, Operation::Read) {
            Operation::Read
        } else {
            Operation::Update
        };
        self.follow_depth += 1;
        let inner = self.rules_at(parent, &a, roles, parent_op);
        self.follow_depth -= 1;
        if inner == Cond::False {
            // No parent passes (no right on it, or past the hop cap): no row, without a subquery.
            return Some(Cond::False);
        }
        Some(exists(
            &parent.table,
            &a,
            vec![(col(&a, id), col(alias, column))],
            inner,
        ))
    }

    /// The model's own record rules for `roles` and `op` (see the module docs).
    fn own_rules(
        &mut self,
        model: &'a Model,
        alias: &Ident,
        roles: &RoleSet,
        op: Operation,
    ) -> Cond {
        let mut parts = Vec::new();
        for (i, rule) in model.rules().iter().enumerate() {
            if rule.roles.is_empty() && op.in_rule(rule.ops) {
                parts.push(self.rule(model, alias, i));
            }
        }
        let mut holders: Vec<RoleRef> = model
            .grants()
            .iter()
            .filter(|g| roles.contains(g.role) && op.granted_by(g))
            .map(|g| g.role)
            .collect();
        holders.sort_unstable();
        holders.dedup();
        let grants_of = |r: RoleRef| -> Vec<usize> {
            model
                .rules()
                .iter()
                .enumerate()
                .filter(|(_, rule)| op.in_rule(rule.ops) && rule.roles.contains(&r))
                .map(|(i, _)| i)
                .collect()
        };
        let per_role: Vec<Vec<usize>> = holders.iter().map(|r| grants_of(*r)).collect();
        if per_role.iter().any(Vec::is_empty) {
            // A role with the right and no grant rule sees every row the restrict rules allow.
            return and(parts);
        }
        let mut compiled: Vec<(usize, Cond)> = Vec::new();
        let mut any = Vec::with_capacity(per_role.len());
        for rules in per_role {
            let mut mine = Vec::with_capacity(rules.len());
            for i in rules {
                if let Some((_, c)) = compiled.iter().find(|(j, _)| *j == i) {
                    mine.push(c.clone());
                } else {
                    let c = self.rule(model, alias, i);
                    compiled.push((i, c.clone()));
                    mine.push(c);
                }
            }
            any.push(or(mine));
        }
        parts.push(or(any));
        and(parts)
    }

    /// One record rule of `model`, compiled as a filter declared by its module; errors point into it.
    fn rule(&mut self, model: &'a Model, alias: &Ident, i: usize) -> Cond {
        let Some(rule) = model.rules().get(i) else {
            return Cond::False;
        };
        let before = self.errors.len();
        let cond = self.node(
            model,
            alias,
            &rule.filter,
            "",
            Reader::Declared(&rule.origin.module),
            false,
        );
        for e in self.errors.iter_mut().skip(before) {
            e.pointer = format!("{}/filter{}", rule.origin.pointer, e.pointer);
            e.message = format!(
                "rule {:?} of {:?}: {}",
                rule.name, rule.origin.module, e.message
            );
        }
        cond
    }
}

#[cfg(test)]
mod tests;
