//! The principal read (docs/decisions.md 7.1 "Principal cache"): who is calling, in one statement.
//!
//! A cold signed-in request used to send the session lookup and then three reads of the user (its
//! row, its companies, its roles), and sign-in the three reads after the password (CLAUDE.md rule
//! 17). [`Db::principal`] composes them: the row a caller's select finds (the session, with its
//! own conditions), the user it names (only when `active` is true), the user's companies as one
//! array, lowest first, and the keys of the role records its roles link to as one array, sorted.
//! It is a trusted framework read, scoped to the tenant by row-level security and by the tenant
//! filter on every table reference (rule 8), never by record rules: a user who may not read users
//! still signs in.
//!
//! ```text
//! SELECT "zn$q".* FROM (SELECT set_config('zn.tenant_id', ..)) AS "zn$t" CROSS JOIN LATERAL (
//!   SELECT <start columns>, "zn$u"."active", "zn$u"."company", "zn$u"."tz",
//!     to_jsonb(ARRAY(SELECT "zn$c"."target" FROM <companies link> AS "zn$c"
//!       WHERE "zn$c"."tenant_id" = $1 AND .. "zn$c"."source" = "zn$u"."id" ORDER BY ..)),
//!     to_jsonb(ARRAY(SELECT "zn$r".<key> FROM <role table> AS "zn$r" WHERE "zn$r"."tenant_id" = $1
//!       AND EXISTS (SELECT 1 FROM <roles link> AS "zn$l" WHERE .. "zn$l"."source" = "zn$u"."id")
//!       ORDER BY ..))
//!   FROM <start table> AS s LEFT JOIN <user table> AS "zn$u" ON "zn$u"."tenant_id" = $1
//!     AND "zn$u"."tenant_id" = s."tenant_id" AND "zn$u"."id" = s.<user> AND "zn$u"."active" IS TRUE
//!   WHERE "zn$t"."t" IS NOT NULL AND s."tenant_id" = $1 AND <filter> LIMIT 1 OFFSET 0) AS "zn$q"
//! ```
//!
//! Started from a user id instead, the user table is the root and the start columns are none. The
//! arrays have no cap (a user's companies are data, never capped, rule 18): the statement reads one
//! user's links through their `(tenant_id, source, ..)` index, and its answer is one row.

use crate::db::{Db, Row};
use crate::error::DbError;
use crate::ident::Ident;
use crate::query::{Col, Select, TenantId, Value};
use crate::render;

/// Where users live, from the installed principal declaration: the user table and its columns, the
/// link tables of its companies and roles, and the role table's key column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserShape {
    /// The user model's table.
    pub table: Ident,
    /// Its boolean column; only a user whose value is `true` is found.
    pub active: Ident,
    /// Its login column. The record may hold another form than the credential's normalised one; no
    /// principal read selects it, a password write compares it with what its caller read.
    pub login: Ident,
    /// Its current company column.
    pub company: Ident,
    /// Its time zone column, when the declaration names one.
    pub tz: Option<Ident>,
    /// The link table of its companies.
    pub companies: Ident,
    /// The link table of its roles.
    pub roles: Ident,
    /// The role model's table.
    pub role_table: Ident,
    /// The role table's key column (`<module>:<role>`).
    pub role_key: Ident,
    /// The link tables' column naming the user.
    pub source: Ident,
    /// The link tables' column naming the company or the role.
    pub target: Ident,
}

/// What the read starts from. Its `Debug` never shows the start select's filter, which holds a
/// session token's hash.
#[derive(Clone, PartialEq)]
pub enum Start {
    /// The user with this id (sign-in, once the password is checked).
    User { tenant: TenantId, id: i64 },
    /// The one row `select` finds (its limit is one whatever it says; its order is kept), whose
    /// column `user` names the user: a session with its own conditions.
    Row { select: Box<Select>, user: Col },
}

impl std::fmt::Debug for Start {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::User { tenant, id } => f
                .debug_struct("User")
                .field("tenant", tenant)
                .field("id", id)
                .finish(),
            Self::Row { select, user } => f
                .debug_struct("Row")
                .field("tenant", &select.tenant)
                .field("from", &select.from)
                .field("columns", &select.columns)
                .field("user", user)
                .finish_non_exhaustive(),
        }
    }
}

impl Start {
    #[must_use]
    pub fn tenant(&self) -> TenantId {
        match self {
            Self::User { tenant, .. } => *tenant,
            Self::Row { select, .. } => select.tenant,
        }
    }
}

/// One principal read.
#[derive(Debug, Clone, PartialEq)]
pub struct PrincipalRead<'a> {
    pub shape: &'a UserShape,
    pub start: Start,
}

/// The user a principal read found: active, with its companies and roles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRow {
    /// The current company column's value.
    pub company: Option<i64>,
    /// The time zone column's text value (`None` without the column, or for null).
    pub tz: Option<String>,
    /// The targets of its companies links, lowest first (nulls left out).
    pub companies: Vec<i64>,
    /// The keys of the role records its roles links point at, sorted (nulls left out).
    pub roles: Vec<String>,
}

/// What a principal read found.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    /// The start row's columns as its select lists them; empty when started from a user.
    pub row: Row,
    /// The user, when it exists and is active.
    pub user: Option<UserRow>,
}

/// The ints of a JSON array, nulls left out.
fn ints(v: Option<&Option<Value>>) -> Result<Vec<i64>, DbError> {
    let Some(Some(Value::Json(serde_json::Value::Array(items)))) = v else {
        return Err(shape("the companies array"));
    };
    items
        .iter()
        .filter(|i| !i.is_null())
        .map(|i| i.as_i64().ok_or_else(|| shape("a company id")))
        .collect()
}

/// The texts of a JSON array, nulls left out.
fn texts(v: Option<&Option<Value>>) -> Result<Vec<String>, DbError> {
    let Some(Some(Value::Json(serde_json::Value::Array(items)))) = v else {
        return Err(shape("the roles array"));
    };
    items
        .iter()
        .filter(|i| !i.is_null())
        .map(|i| {
            i.as_str()
                .map(str::to_owned)
                .ok_or_else(|| shape("a role key"))
        })
        .collect()
}

fn shape(what: &str) -> DbError {
    DbError::Decode(format!("a principal read has another shape: {what}"))
}

/// Splits a row of `q`'s statement into the start's columns and the user.
fn decode(q: &PrincipalRead<'_>, mut row: Row) -> Result<Found, DbError> {
    let first = match &q.start {
        Start::User { .. } => 0,
        Start::Row { select, .. } => select.columns.len(),
    };
    let width = first + 4 + usize::from(q.shape.tz.is_some());
    if row.len() != width {
        return Err(shape("the column count"));
    }
    let user_cells = row.split_off(first);
    let user = match user_cells.first() {
        Some(Some(Value::Bool(true))) => {
            let company = match user_cells.get(1) {
                Some(Some(Value::Int(c))) => Some(*c),
                _ => None,
            };
            let (tz, arrays) = if q.shape.tz.is_some() {
                let tz = match user_cells.get(2) {
                    Some(Some(Value::Text(t))) => Some(t.clone()),
                    _ => None,
                };
                (tz, 3)
            } else {
                (None, 2)
            };
            Some(UserRow {
                company,
                tz,
                companies: ints(user_cells.get(arrays))?,
                roles: texts(user_cells.get(arrays + 1))?,
            })
        }
        // Not joined: no such user, or not active.
        Some(None) => None,
        _ => return Err(shape("the active marker")),
    };
    Ok(Found { row, user })
}

impl Db {
    /// The principal read `q` in one statement on the range lane (a leased scanner under the
    /// tenant's share, or the next reader unprepared without scanners): its answer holds one user's
    /// whole company and role lists, which are never capped, so it stays off the point readers.
    /// `None` when its start row (or its user, started from one) is not there.
    ///
    /// # Errors
    /// As [`Db::select`]; `ZN-S322` when the answer does not have the read's shape.
    pub async fn principal(&self, q: &PrincipalRead<'_>) -> Result<Option<Found>, DbError> {
        let st = render::scoped_principal(q)?;
        let rows = self.range_rows(&st, q.start.tenant()).await?;
        let Some(row) = rows.into_iter().next() else {
            return Ok(None);
        };
        let found = decode(q, row)?;
        if matches!(q.start, Start::User { .. }) && found.user.is_none() {
            return Err(shape("a user row without its user"));
        }
        Ok(Some(found))
    }
}

#[cfg(test)]
mod tests;
