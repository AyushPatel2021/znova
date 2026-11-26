//! The [`PrincipalSource`] built from the installed principal declaration (docs/decisions.md 7.1).
//!
//! A trusted framework read through the `zn-sql` query model: scoped to the tenant by row-level
//! security (the pool's scoped reads as the application role), never `Compiler::scope` and without
//! record rules, so a user who may not read users still signs in. For (tenant, user) it reads, in
//! three concurrent statements: the user row (`active`, `company`, the declared `tz`); the targets of
//! the user's `companies` links; and the key of every role record the user's `roles` links point at.
//!
//! - `None` when the row is missing, `active` is not `true` (null is not true), or the user has no
//!   company link (a user works in some company).
//! - `company` is the field's value when it is one of the linked companies, else the lowest linked id,
//!   so a preference the user may switch never widens what `$ctx companies` grants.
//! - Roles are the key values; a key no installed module declares grants nothing (`role_set`).
//! - `tz` is the declared field's value when the database's time-zone data knows it, else `UTC`.

use zn_auth::{Principal, PrincipalSource};
use zn_engine::compile::ROOT_ALIAS;
use zn_engine::physical::{LINK_SOURCE, LINK_TARGET};
use zn_engine::registry::{self, Field, Model, Storage};
use zn_sql::query::{CmpOp, Col, Cond, Dir, Exists, OrderBy, Select, TableRef, TenantId, Value};
use zn_sql::{Db, DbError, Ident};

use crate::state::AppState;

/// Reads principals from the declaration in the installed registry.
#[derive(Clone)]
pub struct Principals {
    state: AppState,
}

impl Principals {
    /// `None` when no installed module declares a principal ([`zn_engine::registry::Registry::principal`]): then nobody
    /// signs in.
    #[must_use]
    pub fn new(state: AppState) -> Option<Self> {
        state.registry().principal()?;
        Some(Self { state })
    }
}

impl PrincipalSource for Principals {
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

fn col(alias: &Ident, column: &Ident) -> Col {
    Col {
        alias: alias.clone(),
        column: column.clone(),
    }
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

fn int(v: Option<&Option<Value>>) -> Option<i64> {
    match v {
        Some(Some(Value::Int(i))) => Some(*i),
        _ => None,
    }
}

/// What the user row holds.
struct Row {
    company: Option<i64>,
    tz: Option<String>,
}

impl Principals {
    async fn read(
        &self,
        db: &Db,
        tenant: TenantId,
        user: i64,
    ) -> Result<Option<Principal>, DbError> {
        let registry = self.state.registry();
        let Some(p) = registry.principal() else {
            return Ok(None);
        };
        let model = registry
            .get(p.model)
            .ok_or_else(|| broken("the user model"))?;
        let role_model = registry
            .get(p.role_model)
            .ok_or_else(|| broken("the role model"))?;
        let (row, companies, roles) = tokio::try_join!(
            user_row(db, tenant, model, p, user),
            companies(db, tenant, model, p, user),
            roles(db, tenant, model, role_model, p, user),
        )?;
        let Some(row) = row else {
            return Ok(None);
        };
        let Some(&lowest) = companies.first() else {
            return Ok(None);
        };
        let company = row
            .company
            .filter(|c| companies.contains(c))
            .unwrap_or(lowest);
        let tz = self.state.zones().known(db, row.tz.as_deref()).await?;
        Ok(Some(Principal {
            tenant,
            user,
            roles,
            company,
            companies,
            tz,
        }))
    }
}

/// The user row when it exists and `active` is `true`.
async fn user_row(
    db: &Db,
    tenant: TenantId,
    model: &Model,
    p: &registry::Principal,
    user: i64,
) -> Result<Option<Row>, DbError> {
    let t = ident(ROOT_ALIAS)?;
    let mut columns = vec![
        col(&t, column(model, &p.active)?),
        col(&t, column(model, &p.company)?),
    ];
    if let Some(tz) = &p.tz {
        columns.push(col(&t, column(model, tz)?));
    }
    let rows = db
        .select(&Select {
            tenant,
            from: TableRef {
                table: model.table.clone(),
                alias: t.clone(),
            },
            columns,
            filter: Cond::Cmp {
                col: col(&t, &ident("id")?),
                op: CmpOp::Eq,
                value: Value::Int(user),
            },
            order: vec![],
            limit: Some(1),
            offset: None,
        })
        .await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    if row.first() != Some(&Some(Value::Bool(true))) {
        return Ok(None);
    }
    let tz = match row.get(2) {
        Some(Some(Value::Text(s))) => Some(s.clone()),
        _ => None,
    };
    Ok(Some(Row {
        company: int(row.get(1)),
        tz,
    }))
}

/// The targets of the user's `companies` links, lowest first.
async fn companies(
    db: &Db,
    tenant: TenantId,
    model: &Model,
    p: &registry::Principal,
    user: i64,
) -> Result<Vec<i64>, DbError> {
    let l = ident(ROOT_ALIAS)?;
    let target = ident(LINK_TARGET)?;
    let rows = db
        .select(&Select {
            tenant,
            from: TableRef {
                table: link(model, &p.companies)?.clone(),
                alias: l.clone(),
            },
            columns: vec![col(&l, &target)],
            filter: Cond::Cmp {
                col: col(&l, &ident(LINK_SOURCE)?),
                op: CmpOp::Eq,
                value: Value::Int(user),
            },
            order: vec![OrderBy {
                col: col(&l, &target),
                dir: Dir::Asc,
                nulls_first: false,
            }],
            limit: None,
            offset: None,
        })
        .await?;
    Ok(rows.iter().filter_map(|r| int(r.first())).collect())
}

/// The keys of the role records the user's `roles` links point at, sorted.
async fn roles(
    db: &Db,
    tenant: TenantId,
    model: &Model,
    role_model: &Model,
    p: &registry::Principal,
    user: i64,
) -> Result<Vec<String>, DbError> {
    let r = ident(ROOT_ALIAS)?;
    let l = ident("l")?;
    let key = column(role_model, &p.role_key)?;
    let rows = db
        .select(&Select {
            tenant,
            from: TableRef {
                table: role_model.table.clone(),
                alias: r.clone(),
            },
            columns: vec![col(&r, key)],
            filter: Cond::Exists(Box::new(Exists {
                from: TableRef {
                    table: link(model, &p.roles)?.clone(),
                    alias: l.clone(),
                },
                join: vec![(col(&l, &ident(LINK_TARGET)?), col(&r, &ident("id")?))],
                filter: Cond::Cmp {
                    col: col(&l, &ident(LINK_SOURCE)?),
                    op: CmpOp::Eq,
                    value: Value::Int(user),
                },
            })),
            order: vec![OrderBy {
                col: col(&r, key),
                dir: Dir::Asc,
                nulls_first: false,
            }],
            limit: None,
            offset: None,
        })
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| match row.into_iter().next() {
            Some(Some(Value::Text(k))) => Some(k),
            _ => None,
        })
        .collect())
}

/// Every record id of the company model the installed principal declares, lowest first: the
/// companies of a job run as a role (docs/decisions.md 2.3). A trusted framework read, like the rest
/// of this file. Empty when no module declares a principal.
///
/// # Errors
/// Database errors, or a declaration that no longer resolves.
pub async fn every_company(
    registry: &registry::Registry,
    tx: &zn_sql::Tx,
    tenant: TenantId,
) -> Result<Vec<i64>, DbError> {
    let Some(p) = registry.principal() else {
        return Ok(Vec::new());
    };
    let company = registry
        .get(p.model)
        .and_then(|m| field(m, &p.companies).ok())
        .and_then(|f| f.target)
        .and_then(|t| registry.get(t))
        .ok_or_else(|| broken("the company model"))?;
    let c = ident(ROOT_ALIAS)?;
    let id = ident("id")?;
    let rows = tx
        .select(&Select {
            tenant,
            from: TableRef {
                table: company.table.clone(),
                alias: c.clone(),
            },
            columns: vec![col(&c, &id)],
            filter: Cond::True,
            order: vec![OrderBy {
                col: col(&c, &id),
                dir: Dir::Asc,
                nulls_first: false,
            }],
            limit: None,
            offset: None,
        })
        .await?;
    Ok(rows.iter().filter_map(|r| int(r.first())).collect())
}
