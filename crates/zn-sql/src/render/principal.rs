//! The statement of a principal read ([`crate::principal`]): the start row, its user, the user's
//! companies and roles, in one scoped statement with the tenant filter on every table reference.

use super::{TENANT, Writer, and_filter, open_scope, order};
use crate::error::RenderError;
use crate::ident::Ident;
use crate::principal::{PrincipalRead, Start, UserShape};
use crate::query::{Statement, Value};

/// The user side's alias, the arrays' and the role link's (`$` never occurs in an [`Ident`], so
/// none collides with the start select's aliases).
const USER: &str = "\"zn$u\"";
const COMPANY: &str = "\"zn$c\"";
const ROLE: &str = "\"zn$r\"";
const ROLE_LINK: &str = "\"zn$l\"";

/// `<alias>."<column>"` for one of the fixed aliases above.
fn fixed(w: &mut Writer, alias: &str, column: &Ident) {
    w.push(alias);
    w.push(".");
    w.ident(column);
}

/// `<alias>."id"`.
fn id(w: &mut Writer, alias: &str) {
    w.push(alias);
    w.push(".\"id\"");
}

/// `<alias>."tenant_id" = $1::int8 AND <alias>."tenant_id" = <outer>."tenant_id"`.
fn tenant_join(w: &mut Writer, alias: &str, outer: &str) {
    w.push(alias);
    w.push(".\"tenant_id\" = ");
    w.push(TENANT);
    w.push(" AND ");
    w.push(alias);
    w.push(".\"tenant_id\" = ");
    w.push(outer);
    w.push(".\"tenant_id\"");
}

/// ` AS "c<n>"`, and the next number.
fn out(w: &mut Writer, n: &mut usize) {
    w.push(" AS \"c");
    w.push(&n.to_string());
    w.push("\"");
    *n += 1;
}

/// The user's columns and arrays, after the start's `first` columns.
fn user_columns(w: &mut Writer, s: &UserShape, first: usize) {
    let mut n = first;
    for column in [&s.active, &s.company].into_iter().chain(&s.tz) {
        if n > 0 {
            w.push(", ");
        }
        fixed(w, USER, column);
        out(w, &mut n);
    }
    w.push(", to_jsonb(ARRAY(SELECT ");
    fixed(w, COMPANY, &s.target);
    w.push(" FROM ");
    w.ident(&s.companies);
    w.push(" AS ");
    w.push(COMPANY);
    w.push(" WHERE ");
    tenant_join(w, COMPANY, USER);
    w.push(" AND ");
    fixed(w, COMPANY, &s.source);
    w.push(" = ");
    id(w, USER);
    w.push(" ORDER BY ");
    fixed(w, COMPANY, &s.target);
    w.push(" ASC NULLS LAST))");
    out(w, &mut n);
    w.push(", to_jsonb(ARRAY(SELECT ");
    fixed(w, ROLE, &s.role_key);
    w.push(" FROM ");
    w.ident(&s.role_table);
    w.push(" AS ");
    w.push(ROLE);
    w.push(" WHERE ");
    w.push(ROLE);
    w.push(".\"tenant_id\" = ");
    w.push(TENANT);
    w.push(" AND EXISTS (SELECT 1 FROM ");
    w.ident(&s.roles);
    w.push(" AS ");
    w.push(ROLE_LINK);
    w.push(" WHERE ");
    tenant_join(w, ROLE_LINK, ROLE);
    w.push(" AND ");
    fixed(w, ROLE_LINK, &s.target);
    w.push(" = ");
    id(w, ROLE);
    w.push(" AND ");
    fixed(w, ROLE_LINK, &s.source);
    w.push(" = ");
    id(w, USER);
    w.push(") ORDER BY ");
    fixed(w, ROLE, &s.role_key);
    w.push(" ASC NULLS LAST))");
    out(w, &mut n);
}

/// The statement of `q`; it sets the tenant itself (one statement, one implicit transaction).
///
/// # Errors
/// `ZN-S302` a start select without columns, alias errors (`ZN-S304`, `ZN-S309`), and what its
/// filter or order fails with (`ZN-S306`, `ZN-S308`).
pub fn scoped_principal(q: &PrincipalRead<'_>) -> Result<Statement, RenderError> {
    let s = q.shape;
    let mut w = Writer::for_read(q.start.tenant().0);
    match &q.start {
        Start::User { id: user, .. } => {
            open_scope(&mut w);
            w.push("SELECT ");
            user_columns(&mut w, s, 0);
            w.push(" FROM ");
            w.ident(&s.table);
            w.push(" AS ");
            w.push(USER);
            w.push(" WHERE \"zn$t\".\"t\" IS NOT NULL AND ");
            w.push(USER);
            w.push(".\"tenant_id\" = ");
            w.push(TENANT);
            w.push(" AND ");
            id(&mut w, USER);
            w.push(" = ");
            w.value(&Value::Int(*user));
            w.push(" AND ");
            fixed(&mut w, USER, &s.active);
            w.push(" IS TRUE");
        }
        Start::Row { select, user } => {
            if select.columns.is_empty() {
                return Err(RenderError::Empty("principal start columns"));
            }
            w.enter(&select.from.alias)?;
            open_scope(&mut w);
            w.push("SELECT ");
            let mut n = 0;
            for c in &select.columns {
                if n > 0 {
                    w.push(", ");
                }
                w.col(c)?;
                out(&mut w, &mut n);
            }
            user_columns(&mut w, s, n);
            w.push(" FROM ");
            w.ident(&select.from.table);
            w.push(" AS ");
            w.ident(&select.from.alias);
            w.push(" LEFT JOIN ");
            w.ident(&s.table);
            w.push(" AS ");
            w.push(USER);
            w.push(" ON ");
            w.push(USER);
            w.push(".\"tenant_id\" = ");
            w.push(TENANT);
            w.push(" AND ");
            w.push(USER);
            w.push(".\"tenant_id\" = ");
            w.ident(&select.from.alias);
            w.push(".\"tenant_id\" AND ");
            id(&mut w, USER);
            w.push(" = ");
            w.col(user)?;
            w.push(" AND ");
            fixed(&mut w, USER, &s.active);
            w.push(" IS TRUE WHERE \"zn$t\".\"t\" IS NOT NULL AND ");
            w.tenant_filter(&select.from.alias);
            and_filter(&mut w, &select.filter)?;
            order(&mut w, &select.order)?;
        }
    }
    w.push(" LIMIT 1 OFFSET 0) AS \"zn$q\"");
    w.finish()
}
