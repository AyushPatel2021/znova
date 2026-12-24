//! The audit records of writes to user records, the principal model's (docs/decisions.md 7.7 "As
//! built (AUDIT-1, the user writers)"): the shared write path ([`super::apply::Writer`]) notes what
//! a write did to a user, and the commit appends one record per user and kind in its own wave,
//! after the draw and before the `COMMIT` (one statement more each, no round trip more up to
//! `MAX_WAVE_ITEMS` closing statements, one per full wave past them):
//!
//! - `user.create` for each user record created, with whether it may sign in and its roles;
//! - `user.roles` when a write changed a user's role links (a list sent again unchanged writes
//!   none), with what the write gave: the whole list, or the roles added and removed;
//! - `user.disable` and `user.enable` when a write turned the active marker off or on (a form save
//!   sending the value it already holds writes none).
//!
//! The actor is the calling user (none for a role run or a caller with no user yet), `via` the path
//! the write came through: `api` for the record API, `action` for an action, `job` for a schedule
//! page. A tool writing for an operator (`zn tenant create`) names `cli:<operator>` and no actor. A refused write
//! commits nothing, so it leaves no record. Bodies hold ids only (7.7 "Personal data").

use zn_sql::Fixed;
use zn_sql::audit::{self, AuditError, Body, BodyLimit, RolesChange, Via};
use zn_sql::query::TenantId;

use super::changes::Links;

/// What a write did to one user, noted as it happened.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Noted {
    Created { active: bool, roles: Vec<i64> },
    Roles(Links),
    Active(bool),
}

/// The user records one write makes, in the order it made them.
#[derive(Debug, Default)]
pub(crate) struct UserAudits {
    actor: Option<i64>,
    /// The path the write came through, set when the records are taken ([`UserAudits::via`]).
    via: &'static str,
    /// Per record: the principal model's id, the user's id and what happened.
    records: Vec<(String, i64, Noted)>,
    /// The operator a tool wrote for (`cli:<operator>`): when set, the records name it as `via` and
    /// have no actor, whatever path the write took ([`UserAudits::for_operator`]).
    operator: Option<Via>,
}

impl UserAudits {
    /// No record yet, for a write by `actor`. A caller with no user yet (`zn tenant create` acts as
    /// user 0 while it makes a tenant's first administrator) writes with no actor, as an operator
    /// does: the log takes user ids from 1 (`ZN-A562`).
    pub(crate) fn new(actor: Option<i64>) -> Self {
        Self {
            actor: actor.filter(|user| *user >= 1),
            via: "api",
            records: Vec::new(),
            operator: None,
        }
    }

    /// User `user` of `model` created, able to sign in when `active`, with `roles`.
    pub(crate) fn created(&mut self, model: &str, user: i64, active: bool, roles: &[i64]) {
        let noted = Noted::Created {
            active,
            roles: roles.to_vec(),
        };
        self.records.push((model.to_owned(), user, noted));
    }

    /// The role links of user `user` changed by `change`.
    pub(crate) fn roles(&mut self, model: &str, user: i64, change: &Links) {
        self.records
            .push((model.to_owned(), user, Noted::Roles(change.clone())));
    }

    /// User `user`'s active marker written: a record only when it went from `was` to another value.
    pub(crate) fn active(&mut self, model: &str, user: i64, was: bool, now: bool) {
        if was != now {
            self.records
                .push((model.to_owned(), user, Noted::Active(now)));
        }
    }

    /// The records, appended as coming through `via` (`api`, `action`, `job`).
    pub(crate) fn via(mut self, via: &'static str) -> Self {
        self.via = via;
        self
    }

    /// The appends of every record to `tenant`'s chain, in the order noted, each body within
    /// `limit`.
    ///
    /// # Errors
    /// `ZN-A562` a body that is no record (a model that is no framework name), `ZN-A563` one over
    /// `limit`, both before anything is sent.
    pub(crate) fn appends(
        &self,
        tenant: TenantId,
        limit: BodyLimit,
    ) -> Result<Vec<Fixed>, AuditError> {
        self.records
            .iter()
            .map(|(model, user, noted)| {
                let (actor, via) = self.who()?;
                let body = match noted {
                    Noted::Created { active, roles } => {
                        Body::user_create(actor, via, model, *user, (*active, roles))
                    }
                    Noted::Roles(Links::Set(set)) => {
                        Body::user_roles(actor, via, model, *user, RolesChange::Set(set))
                    }
                    Noted::Roles(Links::Delta { add, remove }) => Body::user_roles(
                        actor,
                        via,
                        model,
                        *user,
                        RolesChange::Delta { add, remove },
                    ),
                    Noted::Active(active) => Body::user_active(actor, via, model, *user, *active),
                }?;
                audit::append(tenant, &body, limit)
            })
            .collect()
    }
}

// ── The operator a tool acts for | docs/decisions.md 7.7 "Who and how" ──

impl UserAudits {
    /// These records written for `operator` (`cli:<operator>`, [`crate::caller::Operator`]) when
    /// given: they name it as `via` and have no actor, as the operator's password reset does.
    pub(crate) fn for_operator(mut self, operator: Option<&Via>) -> Self {
        self.operator = operator.cloned();
        self
    }

    /// The actor and `via` of every record: the operator with no actor when a tool wrote for one,
    /// else the calling user and the path.
    ///
    /// # Errors
    /// `ZN-A562` for a path that is no `via` name.
    fn who(&self) -> Result<(Option<i64>, Via), AuditError> {
        Ok(match &self.operator {
            Some(operator) => (None, operator.clone()),
            None => (self.actor, Via::named(self.via)?),
        })
    }

    /// The operator a tool wrote for, if any: the write's `sequence.explicit` record names it too
    /// ([`super::key::commit`]).
    pub(crate) fn operator(&self) -> Option<&Via> {
        self.operator.as_ref()
    }
}

#[cfg(test)]
mod tests;
