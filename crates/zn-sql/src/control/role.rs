//! What the control connection's role reaches ([`Control::role`]; docs/decisions.md 7.1 "The control
//! connection runs as the control role alone"): the pool role's facts ([`crate::db::ROLE`]) and,
//! for the control role only, whether it is a member of the application role and the first table
//! under the tenant policy it holds any privilege on. The tenant policy keys on the session setting
//! `zn.tenant_id`, which any role may set, so a control role reaching a tenant table could read
//! every tenant's rows from the unauthenticated host-lookup path.
//!
//! [`Control::role`]: super::Control::role

use super::stmt;
use crate::db::{PoolRole, ROLE, pool_role};
use crate::ddl::{AppRole, TENANT_POLICY};
use crate::error::DbError;
use crate::query::{Statement, Value};

/// The application role, when the connected role is a member of it in any way (with or without
/// `INHERIT` or `SET`): `$1` its name.
const APP_MEMBER: &str = "(SELECT m.rolname::text FROM pg_roles AS m \
     WHERE m.rolname = $1::text AND pg_has_role(current_user, m.oid, 'MEMBER'))";

/// The first table (by name) carrying the tenant policy (`$2`, [`TENANT_POLICY`]) that the connected
/// role, or any role it is a member of (with or without `INHERIT` or `SET`), holds any privilege on:
/// on the table, on one of its columns, or through `PUBLIC`. One pass over the tenant policies, each checked for
/// the role and its memberships.
const TENANT_TABLE: &str = "(SELECT min(c.oid::regclass::text) FROM pg_policy AS p \
     JOIN pg_class AS c ON c.oid = p.polrelid WHERE p.polname = $2::text \
     AND EXISTS (SELECT 1 FROM pg_roles AS m WHERE pg_has_role(current_user, m.oid, 'MEMBER') \
     AND (has_table_privilege(m.oid, c.oid, \
     'SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER, MAINTAIN') \
     OR has_any_column_privilege(m.oid, c.oid, 'SELECT, INSERT, UPDATE, REFERENCES'))))";

/// The control connection's role, as [`PoolRole`] judges a pool's, and what it reaches of the
/// tenants' rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlRole {
    /// The connected role, its login role and its way out of row-level security, if any.
    pub role: PoolRole,
    /// The application role's name when the connected role is a member of it (or is it).
    pub app_member: Option<String>,
    /// The first table under the tenant policy the role, or a role it is a member of, holds a
    /// privilege on.
    pub tenant_table: Option<String>,
}

/// The one statement of [`Control::role`](super::Control::role): [`ROLE`]'s columns, then
/// [`APP_MEMBER`] and [`TENANT_TABLE`].
pub(super) fn statement(app_role: &AppRole) -> Statement {
    stmt(
        &format!("SELECT q.*, {APP_MEMBER}, {TENANT_TABLE} FROM ({ROLE}) AS q"),
        vec![
            Value::Text(app_role.ident().as_str().to_owned()),
            Value::Text(TENANT_POLICY.to_owned()),
        ],
    )
}

/// The [`ControlRole`] in the rows of [`statement`].
///
/// # Errors
/// `ZN-S322` when the answer has another shape.
pub(super) fn control_role(rows: &[Vec<Option<Value>>]) -> Result<ControlRole, DbError> {
    let text = |v: &Option<Value>| match v {
        Some(Value::Text(t)) => Some(t.clone()),
        _ => None,
    };
    match rows.first().map(Vec::as_slice) {
        Some([pool @ .., app, table]) if pool.len() == 7 => Ok(ControlRole {
            role: pool_role(&[pool.to_vec()])?,
            app_member: text(app),
            tenant_table: text(table),
        }),
        _ => Err(DbError::Decode(
            "the control role has no row of nine columns".to_owned(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ident::Ident;

    type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

    fn row(app: Option<&str>, table: Option<&str>) -> Vec<Option<Value>> {
        vec![
            Some(Value::Text("zn_control".into())),
            Some(Value::Bool(false)),
            Some(Value::Bool(false)),
            Some(Value::Text("zn_control".into())),
            None,
            Some(Value::Bool(false)),
            None,
            app.map(|a| Value::Text(a.into())),
            table.map(|t| Value::Text(t.into())),
        ]
    }

    #[test]
    fn the_statement_extends_the_pool_role_read_with_two_bound_names() -> Result {
        let st = statement(&AppRole::new(Ident::new("zn_app")?)?);
        assert!(
            st.sql.starts_with("SELECT q.*, (SELECT m.rolname"),
            "{}",
            st.sql
        );
        assert!(
            st.sql.ends_with(&format!("FROM ({ROLE}) AS q")),
            "{}",
            st.sql
        );
        assert_eq!(
            st.params,
            [
                Some(Value::Text("zn_app".into())),
                Some(Value::Text(TENANT_POLICY.into()))
            ]
        );
        Ok(())
    }

    #[test]
    fn a_row_reads_as_the_role_and_what_it_reaches() -> Result {
        let alone = control_role(&[row(None, None)])?;
        assert_eq!(alone.role.name, "zn_control");
        assert_eq!((alone.app_member, alone.tenant_table), (None, None));
        let reaching = control_role(&[row(Some("zn_app"), Some("\"orders\""))])?;
        assert_eq!(reaching.app_member.as_deref(), Some("zn_app"));
        assert_eq!(reaching.tenant_table.as_deref(), Some("\"orders\""));
        Ok(())
    }

    #[test]
    fn another_shape_is_refused() {
        assert!(control_role(&[]).is_err(), "no row");
        let mut short = row(None, None);
        short.pop();
        assert!(control_role(&[short]).is_err(), "eight columns");
        let mut bad = row(None, None);
        bad[1] = Some(Value::Text("t".into()));
        assert!(
            control_role(&[bad]).is_err(),
            "the pool role's columns are checked"
        );
    }
}
