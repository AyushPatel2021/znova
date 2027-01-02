//! The [`PrincipalSource`] built from the installed principal declaration (docs/decisions.md 7.1).
//!
//! A trusted framework read through `zn-sql` ([`zn_sql::principal`]): scoped to the tenant by
//! row-level security and the tenant filter on every table reference, never `Compiler::scope` and
//! without record rules, so a user who may not read users still signs in. One statement reads the
//! user row (only when `active` is `true`; null is not true), the targets of its `companies` links
//! and the key of every role record its `roles` links point at; a signed-in request's refresh reads
//! the session in the same statement ([`PrincipalSource::shape`]).
//!
//! - `None` when the row is missing, `active` is not `true`, or the user has no company link (a
//!   user works in some company).
//! - `company` is the field's value when it is one of the linked companies, else the lowest linked id,
//!   so a preference the user may switch never widens what `$ctx companies` grants.
//! - Roles are the key values; a key no installed module declares grants nothing (`role_set`). The
//!   expanded role set is built once per read ([`PrincipalSource::grants`]) and shared by every
//!   request of the session.
//! - `tz` is the declared field's value when the database's time-zone data knows it, else `UTC`.

use zn_auth::{Principal, PrincipalSource};
use zn_engine::physical::{LINK_SOURCE, LINK_TARGET};
use zn_engine::registry::{self, Field, Model, RoleSet, Storage};
use zn_sql::principal::{PrincipalRead, Start, UserRow, UserShape};
use zn_sql::query::{CmpOp, Col, Cond, Select, TableRef, TenantId, Value};
use zn_sql::{Db, DbError, Ident};

use crate::state::AppState;

/// Reads principals from the declaration in the installed registry.
#[derive(Clone)]
pub struct Principals {
    state: AppState,
    /// The declaration resolved once: the registry never changes while the process runs.
    shape: Result<std::sync::Arc<UserShape>, DbError>,
}

impl Principals {
    /// `None` when no installed module declares a principal ([`zn_engine::registry::Registry::principal`]): then nobody
    /// signs in.
    #[must_use]
    pub fn new(state: AppState) -> Option<Self> {
        let p = state.registry().principal()?;
        let shape = user_shape(state.registry(), p).map(std::sync::Arc::new);
        Some(Self { state, shape })
    }
}

impl PrincipalSource for Principals {
    type Grants = RoleSet;

    fn load(
        &self,
        db: &Db,
        tenant: TenantId,
        user: i64,
    ) -> impl Future<Output = Result<Option<Principal>, DbError>> + Send {
        let this = self.clone();
        let db = db.clone();
        async move { this.read(&db, tenant, user).await }
    }

    fn grants(&self, principal: &Principal) -> RoleSet {
        self.state
            .registry()
            .role_set(principal.roles.iter().map(String::as_str))
    }

    fn shape(&self) -> Result<Option<&UserShape>, DbError> {
        match &self.shape {
            Ok(shape) => Ok(Some(shape)),
            Err(e) => Err(e.clone()),
        }
    }

    fn finish(
        &self,
        db: &Db,
        tenant: TenantId,
        user: i64,
        found: UserRow,
    ) -> impl Future<Output = Result<Option<Principal>, DbError>> + Send {
        let state = self.state.clone();
        let db = db.clone();
        async move { principal(&state, &db, tenant, user, found).await }
    }
}

/// A broken framework invariant (a name the registry resolved that is no longer valid).
fn broken(what: &str) -> DbError {
    DbError::Decode(format!(
        "the principal declaration does not resolve: {what}"
    ))
}

fn ident(name: &str) -> Result<Ident, DbError> {
    Ident::new(name).map_err(|e| broken(&format!("{name}: {e}")))
}

fn field<'a>(model: &'a Model, name: &str) -> Result<&'a Field, DbError> {
    model
        .field(name)
        .ok_or_else(|| broken(&format!("{}.{name}", model.id)))
}

fn column<'a>(model: &'a Model, name: &str) -> Result<&'a Ident, DbError> {
    field(model, name)?
        .column()
        .ok_or_else(|| broken(&format!("{}.{name} has no column", model.id)))
}

fn link<'a>(model: &'a Model, name: &str) -> Result<&'a Ident, DbError> {
    match &field(model, name)?.storage {
        Storage::Link(table) => Ok(table),
        _ => Err(broken(&format!("{}.{name} has no link table", model.id))),
    }
}

/// Where the declaration's users, companies and roles live.
fn user_shape(
    registry: &registry::Registry,
    p: &registry::Principal,
) -> Result<UserShape, DbError> {
    let model = registry
        .get(p.model)
        .ok_or_else(|| broken("the user model"))?;
    let role_model = registry
        .get(p.role_model)
        .ok_or_else(|| broken("the role model"))?;
    Ok(UserShape {
        table: model.table.clone(),
        active: column(model, &p.active)?.clone(),
        login: column(model, &p.login)?.clone(),
        company: column(model, &p.company)?.clone(),
        tz: p
            .tz
            .as_deref()
            .map(|tz| column(model, tz).cloned())
            .transpose()?,
        companies: link(model, &p.companies)?.clone(),
        roles: link(model, &p.roles)?.clone(),
        role_table: role_model.table.clone(),
        role_key: column(role_model, &p.role_key)?.clone(),
        source: ident(LINK_SOURCE)?,
        target: ident(LINK_TARGET)?,
    })
}

/// The principal of the active user `found`: `None` without a company link.
async fn principal(
    state: &AppState,
    db: &Db,
    tenant: TenantId,
    user: i64,
    found: UserRow,
) -> Result<Option<Principal>, DbError> {
    let UserRow {
        company,
        tz,
        companies,
        roles,
    } = found;
    let Some(&lowest) = companies.first() else {
        return Ok(None);
    };
    let company = company.filter(|c| companies.contains(c)).unwrap_or(lowest);
    let tz = state.zones().known(db, tz.as_deref()).await?;
    Ok(Some(Principal {
        tenant,
        user,
        roles,
        company,
        companies,
        tz,
    }))
}

impl Principals {
    /// The principal of `user`: one statement, then the zone check (cached).
    async fn read(
        &self,
        db: &Db,
        tenant: TenantId,
        user: i64,
    ) -> Result<Option<Principal>, DbError> {
        let Some(shape) = PrincipalSource::shape(self)? else {
            return Ok(None);
        };
        let read = PrincipalRead {
            shape,
            start: Start::User { tenant, id: user },
        };
        let Some(found) = db.principal(&read).await? else {
            return Ok(None);
        };
        let Some(row) = found.user else {
            return Ok(None);
        };
        principal(&self.state, db, tenant, user, row).await
    }
}

// ── The stored login, for operator tools | #1006 ──

impl Principals {
    /// The login of `user` as its record stores it, whether the user is active or not; `None`
    /// without such a record. What a password write compares (docs/decisions.md 7.1 "Sign-in and the
    /// credential link"), for a command that created the user or found them through the credential,
    /// which holds only the normalised form. A trusted read like the principal's own, never for a
    /// request path.
    ///
    /// # Errors
    /// As [`Db::select`], and a declaration that does not resolve.
    pub async fn stored_login(
        &self,
        tenant: TenantId,
        user: i64,
    ) -> Result<Option<String>, DbError> {
        let Some(shape) = PrincipalSource::shape(self)? else {
            return Ok(None);
        };
        let alias = ident("u")?;
        let at = |column: Ident| Col {
            alias: alias.clone(),
            column,
        };
        let rows = self
            .state
            .db()
            .select(&Select {
                tenant,
                from: TableRef {
                    table: shape.table.clone(),
                    alias: alias.clone(),
                },
                columns: vec![at(shape.login.clone())],
                filter: Cond::Cmp {
                    col: at(ident("id")?),
                    op: CmpOp::Eq,
                    value: Value::Int(user),
                },
                order: vec![],
                limit: Some(1),
                offset: None,
            })
            .await?;
        let login = rows.into_iter().next().and_then(|r| r.into_iter().next());
        Ok(match login {
            Some(Some(Value::Text(login))) => Some(login),
            _ => None,
        })
    }
}
