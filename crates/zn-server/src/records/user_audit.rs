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
//!   sending the value it already holds writes none);
//! - `session.revoke` right after each `user.disable`: the same commit ends every session of that
//!   user ([`UserAudits::disabled`], `zn_auth::credential::revoke_item`), so re-enabling brings
//!   none back (docs/decisions.md 7.7 "Ending sessions");
//! - `user.login` when a write changed a user's login (the record's value or the credential's
//!   sign-in name), with whether the credential was renamed, never the login itself;
//! - `user.companies` when a write changed a user's company links, shaped as `user.roles`;
//! - `user.delete` for each user record deleted, with whether a credential went with it (#669).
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
    Created {
        active: bool,
        roles: Vec<i64>,
    },
    Roles(Links),
    Active(bool),
    /// The login changed; whether the credential was renamed with it.
    Login(bool),
    /// The record deleted; whether a credential went with it.
    Deleted(bool),
    Companies(Links),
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
        let mut out = Vec::with_capacity(self.records.len());
        for (model, user, noted) in &self.records {
            let (actor, via) = self.who()?;
            let body = Self::body(actor, via.clone(), model, *user, noted)?;
            out.push(audit::append(tenant, &body, limit)?);
            if matches!(noted, Noted::Active(false)) {
                let revoke = Body::session_revoke(actor, via, model, *user, false)?;
                out.push(audit::append(tenant, &revoke, limit)?);
            }
        }
        Ok(out)
    }

    /// The record body of one noted change.
    fn body(
        actor: Option<i64>,
        via: Via,
        model: &str,
        user: i64,
        noted: &Noted,
    ) -> Result<Body, AuditError> {
        match noted {
            Noted::Created { active, roles } => {
                Body::user_create(actor, via, model, user, (*active, roles))
            }
            Noted::Roles(Links::Set(set)) => {
                Body::user_roles(actor, via, model, user, RolesChange::Set(set))
            }
            Noted::Roles(Links::Delta { add, remove }) => {
                Body::user_roles(actor, via, model, user, RolesChange::Delta { add, remove })
            }
            Noted::Active(active) => Body::user_active(actor, via, model, user, *active),
            Noted::Login(credential) => Body::user_login(actor, via, model, user, *credential),
            Noted::Deleted(credential) => Body::user_delete(actor, via, model, user, *credential),
            Noted::Companies(Links::Set(set)) => {
                Body::user_companies(actor, via, model, user, RolesChange::Set(set))
            }
            Noted::Companies(Links::Delta { add, remove }) => {
                Body::user_companies(actor, via, model, user, RolesChange::Delta { add, remove })
            }
        }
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

// ── Ending sessions | docs/decisions.md 7.7 "Ending sessions" ──

impl UserAudits {
    /// The users a write turned off (active marker from on to off), each once, in the order noted:
    /// the commit ends their sessions in the same wave.
    pub(crate) fn disabled(&self) -> Vec<i64> {
        let mut out: Vec<i64> = Vec::new();
        for (_, user, noted) in &self.records {
            if matches!(noted, Noted::Active(false)) && !out.contains(user) {
                out.push(*user);
            }
        }
        out
    }

    /// The bump ending every session of the users this write turned off ([`Self::disabled`],
    /// `zn_auth::credential::revoke_item`: one statement for all of them), `None` for none. It
    /// takes the credential rows' locks, so every closing wave sends it before any audit append
    /// (the commit wave [`super::key::commit`] and a schedule page's [`super::apply::Writer::draw_now`]
    /// alike): the audit head's lock stays the last the transaction takes, the order the password
    /// writers keep too (credential first), and no path ends a user without ending their sessions.
    ///
    /// # Errors
    /// The bump's refusals (`ZN-A518`).
    pub(crate) fn revoke(&self, tenant: TenantId) -> Result<Option<Fixed>, crate::error::ApiError> {
        zn_auth::credential::revoke_item(tenant, &self.disabled(), std::time::SystemTime::now())
            .map_err(|e| super::apply::auth_error(&e))
    }
}

// ── Logins, deletes and companies | #669 ──

impl UserAudits {
    /// User `user`'s login written: a record only when it `changed`, the record's value or the
    /// credential's sign-in name (`renamed`, which a change of case alone may leave as it was).
    pub(crate) fn login(&mut self, model: &str, user: i64, changed: bool, renamed: bool) {
        if changed || renamed {
            self.records
                .push((model.to_owned(), user, Noted::Login(renamed)));
        }
    }

    /// User `user` deleted; `credential` when its credential went with it. One record per user.
    pub(crate) fn deleted(&mut self, model: &str, user: i64, credential: bool) {
        self.records
            .push((model.to_owned(), user, Noted::Deleted(credential)));
    }

    /// The company links of user `user` changed by `change`.
    pub(crate) fn companies(&mut self, model: &str, user: i64, change: &Links) {
        self.records
            .push((model.to_owned(), user, Noted::Companies(change.clone())));
    }
}

#[cfg(test)]
mod tests;
